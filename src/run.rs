use crate::asset::AssetSymbol;
use crate::backtest::BacktestPlatform;
use crate::clock::Timing;
use crate::config::platform::PlatformType;
use crate::config::simple::SimpleConfig;
use crate::config::Config;
use crate::db;
use crate::error::GreedError;
use crate::platform;
use crate::platform::FinancialPlatform;
use crate::run::bar_recorder::BarRecorder;
use crate::run::order_reconciler::OrderReconciler;
use crate::run::order_recorder::OrderRecordingPlatform;
use crate::strategy::factory::StrategyProviderFactory;
use crate::strategy::provider::StrategyRunnerProvider;
use crate::strategy::runner::{StrategyRunner, TacticStrategyRunner};
use itertools::Itertools;
use log::warn;
use std::ffi::OsStr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

mod bar_recorder;
mod order_reconciler;
mod order_recorder;

#[derive(Debug, Default, PartialEq)]
pub struct GreedRunnerArgs {
    pub config_path: PathBuf,
    pub db_path: Option<PathBuf>,
    pub is_simulated: bool,
    pub record_history: bool,
}

pub struct GreedRunner {
    run_interval: u64,
    config_strategy: Box<dyn StrategyRunner>,
    strategy_providers: Vec<Box<dyn StrategyRunnerProvider>>,
    config_assets: Vec<AssetSymbol>,
    platform: Arc<dyn FinancialPlatform>,
    bar_recorder: Option<BarRecorder>,
    order_reconciler: Option<OrderReconciler>,
    db_path: PathBuf,
    record_history: bool,
    timing: Timing,
}

impl GreedRunner {
    pub async fn new(
        config: Config,
        config_path: PathBuf,
        platform: Arc<dyn FinancialPlatform>,
        db_path: PathBuf,
        record_history: bool,
    ) -> Result<Self, GreedError> {
        Self::with_timing(
            config,
            config_path,
            platform,
            db_path,
            record_history,
            Timing::default(),
        )
        .await
    }

    /// Like `new`, but reads time from `timing` and paces with it. A backtest passes a
    /// simulated clock and no pacing, then drives ticks with `evaluate_strategies`.
    pub async fn with_timing(
        config: Config,
        config_path: PathBuf,
        platform: Arc<dyn FinancialPlatform>,
        db_path: PathBuf,
        record_history: bool,
        timing: Timing,
    ) -> Result<Self, GreedError> {
        let config_strategy = Box::new(TacticStrategyRunner::from_config_with_timing(
            &config, &platform, &timing,
        ));
        let factory = StrategyProviderFactory::new(&config, config_path, &platform)
            .with_timing(timing.clone());
        let strategy_providers = factory.create_providers().await?;

        // Accumulate assets from all providers
        let mut config_assets = Vec::new();
        for provider in &strategy_providers {
            config_assets.extend(provider.config_assets());
        }
        // Add assets from config strategy
        config_assets.extend(config.tactics.iter().flat_map(|t| t.assets()));

        // Only runs that record history watch prices. Agent strategies pick their own assets at
        // runtime, so only the symbols named in configs are recorded.
        let bar_recorder = record_history.then(|| {
            BarRecorder::new(
                platform.clone(),
                db_path.clone(),
                config_assets.iter().cloned().unique().collect(),
            )
        });

        let order_reconciler =
            record_history.then(|| OrderReconciler::new(platform.clone(), db_path.clone()));

        Ok(Self {
            run_interval: config.interval,
            config_strategy,
            strategy_providers,
            config_assets,
            platform,
            bar_recorder,
            order_reconciler,
            db_path,
            record_history,
            timing,
        })
    }

    /// A runner for simulations: it can only talk to the given backtest platform, and it has no
    /// database or history recording at all, so a simulation can't write anything down.
    pub async fn for_simulation(
        config: Config,
        config_path: PathBuf,
        platform: Arc<BacktestPlatform>,
        timing: Timing,
    ) -> Result<Self, GreedError> {
        Self::with_timing(config, config_path, platform, PathBuf::new(), false, timing).await
    }

    pub async fn from_args(
        args: GreedRunnerArgs,
        db_path: PathBuf,
    ) -> Result<GreedRunner, GreedError> {
        let (runner, _, _) = Self::from_args_with_platform(args, db_path).await?;
        Ok(runner)
    }

    /// Like `from_args`, but also returns the platform type and the live
    /// platform instance it built, so callers (e.g. the `server` command) can
    /// reuse them elsewhere (e.g. in `AppState`) without reconstructing them.
    pub(crate) async fn from_args_with_platform(
        args: GreedRunnerArgs,
        db_path: PathBuf,
    ) -> Result<(GreedRunner, PlatformType, Arc<dyn FinancialPlatform>), GreedError> {
        let config_path = args.config_path.clone();
        let record_history = args.record_history;
        let config = GreedRunner::read_config(&args).await?;
        let platform_type = config.platform.clone();
        let is_simulated = args.is_simulated;
        let platform = platform::for_type(&platform_type, args.into())?;
        // Runs that record history also record every order placed, whether it comes from a tactic
        // or an agent tool, since they all go through this platform.
        let platform: Arc<dyn FinancialPlatform> = if record_history {
            Arc::new(OrderRecordingPlatform::new(
                platform,
                db_path.clone(),
                is_simulated,
            ))
        } else {
            platform
        };
        let runner = Self::new(
            config,
            config_path,
            platform.clone(),
            db_path,
            record_history,
        )
        .await?;
        Ok((runner, platform_type, platform))
    }

    async fn read_config(args: &GreedRunnerArgs) -> Result<Config, GreedError> {
        let ext = args.config_path.extension();
        if Some(OsStr::new("csv")) == ext {
            let simple_config = SimpleConfig::from_path(&args.config_path).await?;
            Ok(simple_config.into())
        } else {
            Config::from_path(&args.config_path).await
        }
    }

    pub async fn run_loop(&self) {
        let loop_interval = Duration::from_secs(self.run_interval);
        loop {
            self.run_tick(loop_interval).await;
            self.timing.pacer.pause(loop_interval).await;
        }
    }

    async fn run_tick(&self, loop_interval: Duration) {
        self.evaluate_strategies(loop_interval).await;
        // Capture portfolio status and quote history for this cycle.
        self.record_history().await;
    }

    /// Runs every strategy once against the platform, without recording history. This is the
    /// single step an external loop (such as a backtest) drives.
    pub async fn evaluate_strategies(&self, loop_interval: Duration) {
        // Create strategy runners from providers
        let strategy_runners = match self.provide_strategy_runners().await {
            Ok(runners) => runners,
            Err(e) => {
                // If we fail we will sleep for a bit then try again
                warn!("error creating strategy runners: {}", e);
                return;
            }
        };
        // Run each strategy runner
        for runner in strategy_runners {
            let _ = runner.run(&self.config_assets).await;
            self.timing.pacer.pause(loop_interval).await;
        }
        // Run the general strategy from the top level config
        self.config_strategy.run(&self.config_assets).await;
    }

    async fn provide_strategy_runners(&self) -> Result<Vec<Arc<dyn StrategyRunner>>, GreedError> {
        let mut runners = Vec::new();
        for provider in &self.strategy_providers {
            let runner = provider.provide_strategy_runner().await?;
            runners.push(runner);
        }
        Ok(runners)
    }

    // A DB hiccup must not stop trading automation, so failures are logged and swallowed here.
    // Everything that needs the network happens before the DB is opened, so the write lock is
    // held only for the brief inserts: the portfolio status first, then (about once a minute)
    // the bar recorder, which fetches before it writes and takes its own short-lived locks.
    // The inserts are synchronous for now; switch to tokio::task::spawn_blocking if they prove slow.
    async fn record_history(&self) {
        if !self.record_history {
            return;
        }
        self.record_portfolio_status().await;
        if let Some(reconciler) = &self.order_reconciler {
            reconciler.reconcile().await;
        }
        if let Some(recorder) = &self.bar_recorder {
            recorder.record(self.timing.clock.now()).await;
        }
    }

    async fn record_portfolio_status(&self) {
        let account = match self.platform.account().await {
            Ok(account) => account,
            Err(e) => {
                warn!("failed to fetch account for portfolio status: {}", e);
                return;
            }
        };
        let connection = match db::open_for_write_with_retry(&self.db_path).await {
            Ok(connection) => connection,
            Err(e) => {
                warn!("failed to open db for this tick's writes: {}", e);
                return;
            }
        };
        if let Err(e) = db::portfolio_status::insert(&connection, &account) {
            warn!("failed to write portfolio status: {}", e);
        }
    }
}

#[cfg(test)]
mod test {
    use crate::asset::AssetSymbol;
    use crate::clock::{SimulatedClock, Timing};
    use crate::config::strategy::StrategyConfig;
    use crate::config::Config;
    use crate::db::bootstrap_at;
    use crate::fixture;
    use crate::platform::account::Account;
    use crate::platform::quote::Quote;
    use crate::platform::MockPlatform;
    use crate::run::GreedRunner;
    use chrono::{TimeZone, Utc};
    use duckdb::Connection;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::Duration;
    use uuid::Uuid;

    #[tokio::test]
    async fn run_tick_writes_portfolio_status_row_per_tick() {
        let db_path = temp_db_path();
        bootstrap_at(&db_path).expect("bootstrap should succeed");
        let platform = MockPlatform::new().with_account(Account::fixture()).arc();
        let config = Config {
            interval: 1,
            ..Default::default()
        };
        let runner = GreedRunner::new(
            config,
            PathBuf::from("unused.toml"),
            platform,
            db_path.clone(),
            true,
        )
        .await
        .expect("runner should build");

        for _ in 0..10 {
            runner.run_tick(Duration::from_secs(1)).await;
        }

        assert_eq!(table_row_count(&db_path, "portfolio_status"), 10);
        std::fs::remove_file(&db_path).ok();
    }

    #[tokio::test]
    async fn run_tick_records_minute_bars_once_per_minute() {
        use crate::platform::bar::Bar;
        use crate::platform::bars::Bars;
        use chrono::Duration as ChronoDuration;
        let db_path = temp_db_path();
        bootstrap_at(&db_path).expect("bootstrap should succeed");
        let mut config = fixture::config("config_single_tactic.toml").await;
        config.interval = 0;
        let bar_time = Utc.with_ymd_and_hms(2026, 1, 5, 14, 25, 0).unwrap();
        let platform = MockPlatform::new()
            .with_account(Account::fixture())
            .with_quotes(vec![Quote::fixture(AssetSymbol::new("VTI"))])
            .with_bars(Bars {
                symbol: AssetSymbol::new("VTI"),
                bars: vec![Bar {
                    timestamp: bar_time,
                    open: 1.0,
                    high: 2.0,
                    low: 0.5,
                    close: 1.5,
                    volume: 10,
                }],
            })
            .arc();
        let clock = std::sync::Arc::new(SimulatedClock::new(
            Utc.with_ymd_and_hms(2026, 1, 5, 14, 45, 5).unwrap(),
        ));
        let runner = GreedRunner::with_timing(
            config,
            PathBuf::from("unused.toml"),
            platform,
            db_path.clone(),
            true,
            Timing::new(clock.clone(), std::sync::Arc::new(crate::clock::NoPacer)),
        )
        .await
        .expect("runner should build");

        for _ in 0..10 {
            runner.run_tick(Duration::from_secs(0)).await;
        }

        assert_eq!(table_row_count(&db_path, "portfolio_status"), 10);
        assert_eq!(table_row_count(&db_path, "stock_bars"), 1);
        assert_eq!(table_row_count(&db_path, "backfill_coverage"), 1);

        // A minute later the recorder covers just the newly completed minute.
        clock.advance(ChronoDuration::minutes(1));
        runner.run_tick(Duration::from_secs(0)).await;
        assert_eq!(table_row_count(&db_path, "backfill_coverage"), 2);
        std::fs::remove_file(&db_path).ok();
    }

    #[tokio::test]
    async fn run_tick_skips_writes_when_record_history_disabled() {
        let db_path = temp_db_path();
        bootstrap_at(&db_path).expect("bootstrap should succeed");
        let mut config = fixture::config("config_strategic.toml").await;
        config.interval = 0;
        let platform = MockPlatform::new()
            .with_account(Account::fixture())
            .with_quotes(vec![Quote::fixture(AssetSymbol::new("VTI"))])
            .arc();
        let runner = GreedRunner::new(
            config,
            fixture::path("config_strategic.toml"),
            platform,
            db_path.clone(),
            false,
        )
        .await
        .expect("runner should build");

        for _ in 0..10 {
            runner.run_tick(Duration::from_secs(0)).await;
        }

        assert_eq!(table_row_count(&db_path, "portfolio_status"), 0);
        assert_eq!(table_row_count(&db_path, "stock_bars"), 0);
        assert_eq!(table_row_count(&db_path, "backfill_coverage"), 0);
        std::fs::remove_file(&db_path).ok();
    }

    #[tokio::test]
    async fn strategy_tactics_fetch_bars_once_per_utc_day_and_quotes_every_tick() {
        let platform = Arc::new(MockPlatform::new());
        let (runner, clock) = strategy_runner_at_noon(platform.clone()).await;

        runner.evaluate_strategies(Duration::ZERO).await;
        let bars_per_fetch = platform.bar_requests().len();
        for _ in 0..4 {
            clock.advance(chrono::Duration::hours(1));
            runner.evaluate_strategies(Duration::ZERO).await;
        }

        assert!(bars_per_fetch > 0);
        assert_eq!(platform.bar_requests().len(), bars_per_fetch);
        assert_eq!(platform.quote_request_count(), 5);
    }

    #[tokio::test]
    async fn strategy_tactics_refetch_bars_on_the_next_utc_day() {
        let platform = Arc::new(MockPlatform::new());
        let (runner, clock) = strategy_runner_at_noon(platform.clone()).await;

        runner.evaluate_strategies(Duration::ZERO).await;
        let bars_per_fetch = platform.bar_requests().len();
        clock.advance(chrono::Duration::days(1));
        runner.evaluate_strategies(Duration::ZERO).await;

        assert_eq!(platform.bar_requests().len(), bars_per_fetch * 2);
    }

    #[tokio::test]
    async fn strategy_tactics_retry_a_failed_bar_fetch_on_the_next_tick() {
        let platform = Arc::new(
            MockPlatform::new().with_bars_results(vec![Err("bars unavailable".to_string())]),
        );
        let (runner, _) = strategy_runner_at_noon(platform.clone()).await;

        // The first tick fails on its first bar request, so it never gets to quotes.
        runner.evaluate_strategies(Duration::ZERO).await;
        assert_eq!(platform.bar_requests().len(), 1);
        assert_eq!(platform.quote_request_count(), 0);

        runner.evaluate_strategies(Duration::ZERO).await;
        let after_retry = platform.bar_requests().len();
        runner.evaluate_strategies(Duration::ZERO).await;

        assert!(after_retry > 1);
        assert_eq!(platform.bar_requests().len(), after_retry);
        assert_eq!(platform.quote_request_count(), 2);
    }

    /// A runner whose only tactics come from a strategy file, on a simulated clock.
    async fn strategy_runner_at_noon(
        platform: Arc<MockPlatform>,
    ) -> (GreedRunner, Arc<SimulatedClock>) {
        let config = Config {
            interval: 3600,
            strategies: vec![StrategyConfig::LocalFile {
                path: "config_single_tactic.toml".to_string(),
                properties: Default::default(),
            }],
            ..Default::default()
        };
        let clock = Arc::new(SimulatedClock::new(
            Utc.with_ymd_and_hms(2026, 1, 5, 12, 0, 0).unwrap(),
        ));
        let runner = GreedRunner::with_timing(
            config,
            fixture::path("config_strategic.toml"),
            platform,
            PathBuf::from("unused.toml"),
            false,
            Timing::simulated(clock.clone()),
        )
        .await
        .expect("runner should build");
        (runner, clock)
    }

    #[tokio::test(start_paused = true)]
    async fn evaluate_strategies_skips_history_and_pacing_when_simulated() {
        let db_path = temp_db_path();
        bootstrap_at(&db_path).expect("bootstrap should succeed");
        let mut config = fixture::config("config_single_tactic.toml").await;
        config.interval = 3600;
        let platform = MockPlatform::new()
            .with_account(Account::fixture())
            .with_quotes(vec![Quote::fixture(AssetSymbol::new("VTI"))])
            .arc();
        let clock = std::sync::Arc::new(SimulatedClock::new(
            Utc.with_ymd_and_hms(2026, 1, 5, 14, 30, 0).unwrap(),
        ));
        let runner = GreedRunner::with_timing(
            config,
            PathBuf::from("unused.toml"),
            platform,
            db_path.clone(),
            true,
            Timing::simulated(clock),
        )
        .await
        .expect("runner should build");
        let start = tokio::time::Instant::now();

        runner.evaluate_strategies(Duration::from_secs(3600)).await;

        assert_eq!(start.elapsed(), Duration::ZERO);
        assert_eq!(table_row_count(&db_path, "portfolio_status"), 0);
        assert_eq!(table_row_count(&db_path, "stock_bars"), 0);
        assert_eq!(table_row_count(&db_path, "backfill_coverage"), 0);
        std::fs::remove_file(&db_path).ok();
    }

    fn table_row_count(db_path: &PathBuf, table: &str) -> i64 {
        let connection = Connection::open(db_path).expect("db should be queryable");
        connection
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .expect("table should be queryable")
    }

    fn temp_db_path() -> PathBuf {
        std::env::temp_dir().join(format!("greed_test_{}.duckdb", Uuid::new_v4()))
    }
}
