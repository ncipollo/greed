use crate::analysis::cache::BarAnalysisCache;
use crate::asset::AssetSymbol;
use crate::backtest::BacktestPlatform;
use crate::clock::Timing;
use crate::config::platform::PlatformType;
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
use crate::strategy::reader::read_config_from_path;
use crate::strategy::reload::{log_symbol_changes, FileWatch, ReloadPolicy};
use crate::strategy::runner::StrategyRunner;
use itertools::Itertools;
use log::{info, warn};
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
    strategy_providers: Vec<Box<dyn StrategyRunnerProvider>>,
    platform: Arc<dyn FinancialPlatform>,
    bar_recorder: Option<BarRecorder>,
    order_reconciler: Option<OrderReconciler>,
    db_path: PathBuf,
    record_history: bool,
    timing: Timing,
    bar_cache: Arc<BarAnalysisCache>,
    platform_type: PlatformType,
    config_reload: Option<ConfigReload>,
}

/// What it takes to follow changes to the main config file.
struct ConfigReload {
    watch: FileWatch,
    /// The `reload_on_change` setting of the config in use.
    opted_in: bool,
    /// Set when a changed config couldn't be applied, so that it is tried again even if the main
    /// file stays as it is: the fix may be in a strategy file.
    retry: bool,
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
        Self::build(
            config,
            config_path,
            platform,
            db_path,
            record_history,
            timing,
            true,
        )
        .await
    }

    async fn build(
        config: Config,
        config_path: PathBuf,
        platform: Arc<dyn FinancialPlatform>,
        db_path: PathBuf,
        record_history: bool,
        timing: Timing,
        allow_reload: bool,
    ) -> Result<Self, GreedError> {
        // One cache for every tactic, top-level or from a strategy, however long its runner lives.
        let bar_cache = Arc::new(BarAnalysisCache::default());
        let factory = StrategyProviderFactory::new(&config, config_path, &platform)
            .with_timing(timing.clone())
            .with_bar_cache(bar_cache.clone());
        let factory = if allow_reload {
            factory
        } else {
            factory.without_reload()
        };
        let strategy_providers = factory.create_providers().await?;

        // Only runs that record history watch prices, and only the symbols named in configs.
        let bar_recorder =
            record_history.then(|| BarRecorder::new(platform.clone(), db_path.clone()));

        let order_reconciler =
            record_history.then(|| OrderReconciler::new(platform.clone(), db_path.clone()));

        Ok(Self {
            run_interval: config.interval,
            strategy_providers,
            platform,
            bar_recorder,
            order_reconciler,
            db_path,
            record_history,
            timing,
            bar_cache,
            platform_type: config.platform,
            config_reload: None,
        })
    }

    /// Follows changes to the main config if it is opted in, which a CSV file always is.
    /// `watch` must have been created before the config was read.
    fn following(mut self, watch: FileWatch, opted_in: bool) -> Self {
        let policy = ReloadPolicy::OnChange { toml: opted_in };
        self.config_reload = policy.watches(watch.path()).then_some(ConfigReload {
            watch,
            opted_in,
            retry: false,
        });
        self
    }

    /// A runner for simulations: it can only talk to the given backtest platform, and it has no
    /// database or history recording at all, so a simulation can't write anything down. It never
    /// reloads configs, so one config applies to the whole run.
    pub async fn for_simulation(
        config: Config,
        config_path: PathBuf,
        platform: Arc<BacktestPlatform>,
        timing: Timing,
    ) -> Result<Self, GreedError> {
        let db_path = PathBuf::new();
        Self::build(config, config_path, platform, db_path, false, timing, false).await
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
        let watch = FileWatch::new(config_path.clone());
        let config = read_config_from_path(&config_path).await?;
        let reload_on_change = config.reload_on_change;
        let platform_type = config.platform.clone();
        let is_simulated = args.is_simulated;
        let platform = platform::for_type(&platform_type, args.into())?;
        // Runs that record history also record every order placed, whether it comes from a tactic,
        // since they all go through this platform.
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
        .await?
        .following(watch, reload_on_change);
        Ok((runner, platform_type, platform))
    }

    pub async fn run_loop(&mut self) {
        loop {
            self.reload_config_if_changed().await;
            let loop_interval = Duration::from_secs(self.run_interval);
            self.run_tick(loop_interval).await;
            self.timing.pacer.pause(loop_interval).await;
        }
    }

    /// Applies a changed main config: its interval, strategies and top-level tactics. It is
    /// applied whole or not at all.
    async fn reload_config_if_changed(&mut self) {
        let Some(reload) = &mut self.config_reload else {
            return;
        };
        let changed = reload.watch.changed();
        if !changed && !reload.retry {
            return;
        }
        reload.retry = false;
        let path = reload.watch.path().to_path_buf();
        let config = match read_config_from_path(&path).await {
            Ok(config) => config,
            Err(e) => {
                warn!(
                    "failed to reload {}, keeping the last good version: {e}",
                    path.display()
                );
                return;
            }
        };
        // Once opted out, only an edit that opts back in is applied.
        let csv_only = ReloadPolicy::OnChange { toml: false };
        if !reload.opted_in && !config.reload_on_change && !csv_only.watches(&path) {
            return;
        }
        let providers = StrategyProviderFactory::new(&config, path.clone(), &self.platform)
            .with_timing(self.timing.clone())
            .with_bar_cache(self.bar_cache.clone())
            .create_providers()
            .await;
        let providers = match providers {
            Ok(providers) => providers,
            Err(e) => {
                reload.retry = true;
                warn!(
                    "failed to apply {}, keeping the last good version: {e}",
                    path.display()
                );
                return;
            }
        };
        reload.opted_in = config.reload_on_change;
        info!("♻️ reloaded {}", path.display());
        if config.platform != self.platform_type {
            warn!("the platform can't change while running; restart greed to apply it");
        }
        let before = self.config_assets();
        self.strategy_providers = providers;
        self.run_interval = config.interval;
        log_symbol_changes(&before, &self.config_assets());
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
        // Read the symbols only once every provider is up to date, so that no strategy runs
        // against a list that is missing another's symbols.
        let config_assets = self.config_assets();
        // Run each strategy runner
        for runner in strategy_runners {
            let _ = runner.run(&config_assets).await;
            self.timing.pacer.pause(loop_interval).await;
        }
    }

    /// The symbols named by any provider's config, as of now.
    fn config_assets(&self) -> Vec<AssetSymbol> {
        self.strategy_providers
            .iter()
            .flat_map(|provider| provider.config_assets())
            .unique()
            .collect()
    }

    async fn provide_strategy_runners(&self) -> Result<Vec<Box<dyn StrategyRunner>>, GreedError> {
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
            recorder
                .record(&self.config_assets(), self.timing.clock.now())
                .await;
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
    use crate::error::GreedError;
    use crate::fixture;
    use crate::platform::account::Account;
    use crate::platform::quote::Quote;
    use crate::platform::MockPlatform;
    use crate::run::GreedRunner;
    use crate::strategy::provider::StrategyRunnerProvider;
    use crate::strategy::reader::read_config_from_path;
    use crate::strategy::reload::FileWatch;
    use crate::strategy::runner::{StrategyRunner, TacticStrategyRunner};
    use async_trait::async_trait;
    use chrono::{TimeZone, Utc};
    use duckdb::Connection;
    use std::any::Any;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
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
    async fn strategy_and_top_level_tactics_share_cached_bars_across_ticks() {
        let platform = Arc::new(MockPlatform::new());
        // Two strategy files and a top-level tactic, all trading VTI.
        let strategy = StrategyConfig::LocalFile {
            path: "config_single_tactic.toml".to_string(),
            properties: Default::default(),
        };
        let config = Config {
            interval: 3600,
            strategies: vec![strategy.clone(), strategy],
            tactics: fixture::config("config_single_tactic.toml").await.tactics,
            ..Default::default()
        };
        let clock = Arc::new(SimulatedClock::new(
            Utc.with_ymd_and_hms(2026, 1, 5, 12, 0, 0).unwrap(),
        ));
        let runner = GreedRunner::with_timing(
            config,
            fixture::path("config_strategic.toml"),
            platform.clone(),
            PathBuf::from("unused.duckdb"),
            false,
            Timing::simulated(clock.clone()),
        )
        .await
        .expect("runner should build");

        for _ in 0..3 {
            runner.evaluate_strategies(Duration::ZERO).await;
            clock.advance(chrono::Duration::hours(1));
        }
        // One symbol's four windows, once, while every tactic gets quotes on every tick.
        assert_eq!(platform.bar_requests().len(), 4);
        assert_eq!(platform.quote_request_count(), 9);

        clock.advance(chrono::Duration::days(1));
        runner.evaluate_strategies(Duration::ZERO).await;
        assert_eq!(platform.bar_requests().len(), 8);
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

    /// A provider whose config gains a symbol every time it is asked for a runner.
    #[derive(Default)]
    struct GrowingProvider {
        assets: Mutex<Vec<AssetSymbol>>,
        seen: Arc<Mutex<Vec<Vec<AssetSymbol>>>>,
    }

    struct SpyRunner(Arc<Mutex<Vec<Vec<AssetSymbol>>>>);

    #[async_trait(?Send)]
    impl StrategyRunner for SpyRunner {
        async fn run(&self, config_assets: &[AssetSymbol]) {
            self.0.lock().unwrap().push(config_assets.to_vec());
        }

        fn as_any(&self) -> &dyn Any {
            self
        }
    }

    #[async_trait]
    impl StrategyRunnerProvider for GrowingProvider {
        async fn provide_strategy_runner(&self) -> Result<Box<dyn StrategyRunner>, GreedError> {
            let mut assets = self.assets.lock().unwrap();
            let symbol = ["VTI", "SPY"][assets.len()];
            assets.push(AssetSymbol::new(symbol));
            Ok(Box::new(SpyRunner(self.seen.clone())))
        }

        fn config_assets(&self) -> Vec<AssetSymbol> {
            self.assets.lock().unwrap().clone()
        }
    }

    #[tokio::test]
    async fn strategies_see_the_symbols_as_of_each_tick() {
        let mut runner = GreedRunner::new(
            Config::default(),
            PathBuf::from("unused.toml"),
            MockPlatform::new().arc(),
            PathBuf::from("unused.duckdb"),
            false,
        )
        .await
        .expect("runner should build");
        let first = GrowingProvider::default();
        let second = GrowingProvider::default();
        let seen = first.seen.clone();
        runner.strategy_providers = vec![Box::new(first), Box::new(second)];

        runner.evaluate_strategies(Duration::ZERO).await;
        runner.evaluate_strategies(Duration::ZERO).await;

        let vti = AssetSymbol::new("VTI");
        let spy = AssetSymbol::new("SPY");
        assert_eq!(
            *seen.lock().unwrap(),
            vec![vec![vti.clone()], vec![vti, spy]]
        );
    }

    #[tokio::test]
    async fn reload_applies_tactics_strategies_and_interval() {
        let dir = ConfigDir::new();
        dir.write("greed.toml", &main_config(60, true, ""));
        let mut runner = dir.runner("greed.toml").await;
        assert!(runner.config_assets().is_empty());

        dir.write("strategy.toml", &tactic("SPY"));
        let added = format!(
            "[[strategies]]\npath = \"strategy.toml\"\n{}",
            tactic("VTI")
        );
        dir.write("greed.toml", &main_config(5, true, &added));
        runner.reload_config_if_changed().await;

        assert_eq!(runner.run_interval, 5);
        assert_eq!(
            runner.config_assets(),
            vec![AssetSymbol::new("SPY"), AssetSymbol::new("VTI")]
        );
        for provider in &runner.strategy_providers {
            let provided = provider.provide_strategy_runner().await.unwrap();
            let provided = provided
                .as_any()
                .downcast_ref::<TacticStrategyRunner>()
                .unwrap();
            assert_eq!(provided.loop_interval(), Duration::from_secs(5));
        }
    }

    #[tokio::test]
    async fn reload_waits_for_a_missing_strategy_file() {
        let dir = ConfigDir::new();
        dir.write("greed.toml", &main_config(60, true, &tactic("VTI")));
        let mut runner = dir.runner("greed.toml").await;

        let strategy = "[[strategies]]\npath = \"strategy.toml\"\n";
        dir.write("greed.toml", &main_config(5, true, strategy));
        runner.reload_config_if_changed().await;
        assert_eq!(runner.run_interval, 60);
        assert_eq!(runner.config_assets(), vec![AssetSymbol::new("VTI")]);

        dir.write("strategy.toml", &tactic("SPY"));
        runner.reload_config_if_changed().await;
        assert_eq!(runner.run_interval, 5);
        assert_eq!(runner.config_assets(), vec![AssetSymbol::new("SPY")]);
    }

    #[tokio::test]
    async fn reload_needs_opting_in() {
        let dir = ConfigDir::new();
        dir.write("greed.toml", &main_config(60, false, ""));
        let mut runner = dir.runner("greed.toml").await;

        dir.write("greed.toml", &main_config(5, true, ""));
        runner.reload_config_if_changed().await;

        assert_eq!(runner.run_interval, 60);
    }

    #[tokio::test]
    async fn opting_out_stops_reloads_until_opting_back_in() {
        let dir = ConfigDir::new();
        dir.write("greed.toml", &main_config(60, true, ""));
        let mut runner = dir.runner("greed.toml").await;

        for (interval, opted_in, expected) in [(5, false, 5), (7, false, 5), (900, true, 900)] {
            dir.write(
                "greed.toml",
                &main_config(interval, opted_in, &tactic("VTI")),
            );
            runner.reload_config_if_changed().await;
            assert_eq!(runner.run_interval, expected);
            // Keeps the next write distinct by size even on a coarse clock.
            dir.write("greed.toml", &main_config(interval, opted_in, ""));
            runner.reload_config_if_changed().await;
        }
    }

    #[tokio::test]
    async fn csv_main_config_reloads_without_opting_in() {
        let header = "asset,amount,buy,sell,skip\n";
        let dir = ConfigDir::new();
        dir.write("greed.csv", &format!("{header}VTI,50,5,1,false\n"));
        let mut runner = dir.runner("greed.csv").await;

        dir.write("greed.csv", &format!("{header}BRK.B,50,5,1,false\n"));
        runner.reload_config_if_changed().await;

        assert_eq!(runner.config_assets(), vec![AssetSymbol::new("BRK.B")]);
    }

    struct ConfigDir(PathBuf);

    impl ConfigDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("greed_config_{}", Uuid::new_v4()));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn write(&self, name: &str, contents: &str) {
            std::fs::write(self.0.join(name), contents).unwrap();
        }

        /// A runner following `name` the way one built from the command line does.
        async fn runner(&self, name: &str) -> GreedRunner {
            let path = self.0.join(name);
            let watch = FileWatch::new(path.clone());
            let config = read_config_from_path(&path).await.unwrap();
            let opted_in = config.reload_on_change;
            GreedRunner::new(
                config,
                path,
                MockPlatform::new().arc(),
                PathBuf::from("unused.duckdb"),
                false,
            )
            .await
            .expect("runner should build")
            .following(watch, opted_in)
        }
    }

    impl Drop for ConfigDir {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).ok();
        }
    }

    fn main_config(interval: u64, reload_on_change: bool, rest: &str) -> String {
        format!("interval = {interval}\nreload_on_change = {reload_on_change}\n{rest}")
    }

    fn tactic(symbol: &str) -> String {
        format!(
            "[[tactics]]\nname = \"t\"\n[tactics.buy]\nfor = {{ stock = \"{symbol}\" }}\nwhen = {{ below_median_percent = 5.0 }}\ndo = {{ buy_percent = 10.0 }}\n"
        )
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
