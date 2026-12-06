//! Backtesting: replay a greed config against stored historical bars.
//!
//! Two guarantees hold by construction, not convention:
//!
//! 1. **No network during simulation.** The only code that may build a live platform is the
//!    preflight backfill ([`preflight::ensure_data`]), which does so through a closure and drops it
//!    before returning. [`simulate`] takes a [`PreparedBacktest`] whose platform is the concrete
//!    [`BacktestPlatform`], so a live platform can't be passed in. With `no_backfill` even the
//!    preflight is skipped: coverage is only checked ([`preflight::check_stored_data`]), so
//!    nothing touches the network or writes.
//! 2. **Nothing is recorded.** Simulation uses `GreedRunner::for_simulation`, which has no database
//!    path, no history recording and no bar recorder. Bars are loaded
//!    through a read-only connection that is closed before the first tick. Only the preflight
//!    backfill writes (`stock_bars`, `backfill_coverage`).

mod engine;
mod market_data;
mod platform;
mod portfolio;
mod preflight;
mod trace;

pub use engine::simulate;
pub use platform::BacktestPlatform;
pub use trace::{BacktestTrace, TraceFormat};

use crate::asset::AssetSymbol;
use crate::backfill::{target_from_parsed_config, BackfillReport};
use crate::clock::SimulatedClock;
use crate::config::platform::PlatformType;
use crate::config::Config;
use crate::db;
use crate::error::GreedError;
use crate::platform::args::PlatformArgs;
use crate::platform::FinancialPlatform;
use crate::progress::{Phase, Progress};
use crate::strategy::reader::read_config_from_path;
use crate::time_range::TimeRangeSpec;
use chrono::{DateTime, Utc};
use market_data::MarketData;
use serde::Serialize;
use std::fmt::{Display, Formatter};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Starting buying power when `--starting-cash` isn't given.
pub const DEFAULT_STARTING_CASH: f64 = 100_000.0;

/// What trading costs in a backtest. Both default to zero, which is a free, frictionless market.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub struct TradingCosts {
    /// A flat dollar fee charged on every fill.
    pub fee: f64,
    /// How far every fill price moves against the trader, in basis points (1 bp = 0.01%).
    pub slippage_bps: f64,
}

impl TradingCosts {
    fn validate(&self) -> Result<(), GreedError> {
        if !self.fee.is_finite() || self.fee < 0.0 {
            return Err(GreedError::new("the fee must be zero or a positive amount"));
        }
        if !self.slippage_bps.is_finite() || self.slippage_bps < 0.0 {
            return Err(GreedError::new(
                "slippage must be zero or a positive number of basis points",
            ));
        }
        Ok(())
    }
}

/// Everything `greed backtest` needs, as parsed from the command line.
#[derive(Debug)]
pub struct BacktestOptions {
    pub config_path: PathBuf,
    pub time_range: TimeRangeSpec,
    pub starting_cash: f64,
    /// Fee and slippage applied to every simulated fill.
    pub costs: TradingCosts,
    /// Fetch missing bars with the paper account's credentials instead of the live account's.
    pub is_simulated: bool,
    /// Overrides the DuckDB path; defaults next to the config like `run` and `backfill`.
    pub db_path: Option<PathBuf>,
    /// Where to write a trace of every simulated trade (`.json`, `.toml` or `.html`).
    pub trace: Option<PathBuf>,
    /// Simulate over the bars already stored; never fetch or write. Gaps are warned about, not
    /// filled.
    pub no_backfill: bool,
}

impl BacktestOptions {
    /// Rejects a starting balance or trading costs that make no sense.
    pub fn validate(&self) -> Result<(), GreedError> {
        if self.starting_cash <= 0.0 || !self.starting_cash.is_finite() {
            return Err(GreedError::new("starting cash must be a positive amount"));
        }
        self.costs.validate()
    }
}

/// A backtest that is ready to simulate: config validated, data backfilled and loaded into
/// memory, and a simulated platform wired to a simulated clock.
pub struct PreparedBacktest {
    pub config: Config,
    pub config_path: PathBuf,
    pub range: Range<DateTime<Utc>>,
    pub symbols: Vec<AssetSymbol>,
    pub platform: Arc<BacktestPlatform>,
    pub clock: Arc<SimulatedClock>,
    pub starting_cash: f64,
    pub bars_loaded: usize,
    /// Where to write the trace, and what collects it, when one was asked for.
    pub trace: Option<(PathBuf, trace::TraceRecorder)>,
}

/// How a simulated run ended.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct BacktestResult {
    pub range: Range<DateTime<Utc>>,
    pub starting_cash: f64,
    /// Cash plus open positions valued at the last close at or before the end of the range.
    pub final_value: f64,
    pub return_percent: f64,
    pub trade_count: usize,
    /// Orders still waiting for a bar when the range ended; they never filled.
    pub unfilled_orders: usize,
    /// The fee and slippage the run was simulated with.
    pub costs: TradingCosts,
}

impl BacktestResult {
    pub fn new(
        range: Range<DateTime<Utc>>,
        starting_cash: f64,
        final_value: f64,
        trade_count: usize,
        unfilled_orders: usize,
        costs: TradingCosts,
    ) -> Self {
        Self {
            range,
            starting_cash,
            final_value,
            return_percent: (final_value - starting_cash) / starting_cash * 100.0,
            trade_count,
            unfilled_orders,
            costs,
        }
    }
}

impl Display for BacktestResult {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        let format = "%Y-%m-%d %H:%M UTC";
        writeln!(
            f,
            "Backtest {} to {}",
            self.range.start.format(format),
            self.range.end.format(format)
        )?;
        writeln!(f, "  starting cash: ${:.2}", self.starting_cash)?;
        writeln!(
            f,
            "  assumptions:   fills at the next bar's open, fee ${:.2}, slippage {} bps",
            self.costs.fee, self.costs.slippage_bps
        )?;
        writeln!(f, "  trades:        {}", self.trade_count)?;
        if self.unfilled_orders > 0 {
            writeln!(f, "  unfilled:      {}", self.unfilled_orders)?;
        }
        writeln!(f, "  return:        {:+.2}%", self.return_percent)?;
        write!(f, "Final value: ${:.2}", self.final_value)
    }
}

/// Runs `greed backtest`: validates the config, makes sure the stored data covers the range
/// (backfilling from the platform if not: the live account, or the paper account when
/// `is_simulated` is set), then simulates.
pub async fn run(
    options: BacktestOptions,
    progress: &Progress,
) -> Result<BacktestResult, GreedError> {
    let is_simulated = options.is_simulated;
    let prepared = prepare(
        options,
        Utc::now(),
        move |config| backfill_platform(config, is_simulated),
        progress,
    )
    .await?;
    simulate(prepared, progress).await
}

fn backfill_platform(
    config: &Config,
    is_simulated: bool,
) -> Result<Arc<dyn FinancialPlatform>, GreedError> {
    crate::platform::for_type(&config.platform, platform_args(is_simulated))
}

fn platform_args(is_simulated: bool) -> PlatformArgs {
    PlatformArgs {
        is_simulated,
        ..PlatformArgs::default()
    }
}

/// Everything before the simulation: validation, the up-front backfill (the only phase that may
/// touch the network or write to the database) and loading bars into memory.
pub(crate) async fn prepare<F>(
    options: BacktestOptions,
    now: DateTime<Utc>,
    make_platform: F,
    progress: &Progress,
) -> Result<PreparedBacktest, GreedError>
where
    F: FnOnce(&Config) -> Result<Arc<dyn FinancialPlatform>, GreedError>,
{
    options.validate()?;
    let config = read_config_from_path(&options.config_path).await?;
    prepare_with_config(config, options, now, make_platform, progress).await
}

/// Runs a backtest for a config that is already parsed (it arrived as JSON, say) purely over
/// the bars already stored: no platform is built and nothing is fetched or written, whatever
/// `options.no_backfill` says. The caller is expected to have backfilled beforehand, which is
/// what [`backfill_for_backtest`] is for. `options.config_path` still locates the strategy
/// files the config names.
pub async fn run_with_config(
    config: Config,
    mut options: BacktestOptions,
    progress: &Progress,
) -> Result<BacktestResult, GreedError> {
    options.validate()?;
    options.no_backfill = true;
    let prepared = prepare_with_config(
        config,
        options,
        Utc::now(),
        |_| {
            Err(GreedError::new(
                "a stored-data backtest never builds a platform",
            ))
        },
        progress,
    )
    .await?;
    simulate(prepared, progress).await
}

/// The backfill half of a backtest, for callers that queue it as a step of its own: fetches
/// whatever is missing for `symbols` over `time_range` plus the look-back the tactics need
/// (what `greed backtest` would fetch first), and reports what it did. Fails if any window
/// couldn't be fetched, since simulating over a hole would be misleading.
pub async fn backfill_for_backtest(
    db_path: &Path,
    symbols: &[AssetSymbol],
    time_range: &TimeRangeSpec,
    platform_type: &PlatformType,
    platform_args: PlatformArgs,
    progress: &Progress,
) -> Result<BackfillReport, GreedError> {
    let now = Utc::now();
    let range = time_range.resolve(now)?;
    preflight::backfill_for_range(
        db_path,
        symbols,
        &range,
        now,
        || crate::platform::for_type(platform_type, platform_args),
        progress,
    )
    .await
}

async fn prepare_with_config<F>(
    config: Config,
    options: BacktestOptions,
    now: DateTime<Utc>,
    make_platform: F,
    progress: &Progress,
) -> Result<PreparedBacktest, GreedError>
where
    F: FnOnce(&Config) -> Result<Arc<dyn FinancialPlatform>, GreedError>,
{
    if config.interval == 0 {
        return Err(GreedError::new(
            "the config's interval must be at least 1 second",
        ));
    }
    if let Some(path) = &options.trace {
        TraceFormat::from_path(path)?;
    }
    let range = options.time_range.resolve(now)?;
    let target = target_from_parsed_config(&config, &options.config_path).await?;
    if target.symbols.is_empty() {
        return Err(GreedError::new("the config trades no symbols to backtest"));
    }
    let db_path = db::path_for_run(&options.config_path, options.db_path.as_deref());
    let needed = if options.no_backfill {
        preflight::check_stored_data(&db_path, &target.symbols, &range, now, progress).await?
    } else {
        preflight::ensure_data(
            &db_path,
            &target.symbols,
            &range,
            now,
            || make_platform(&config),
            progress,
        )
        .await?
    };
    progress.phase(Phase::LoadingData);
    let market = {
        let connection = db::open_read_only_with_retry(&db_path)
            .await?
            .ok_or_else(|| {
                if options.no_backfill {
                    GreedError::new(&format!(
                        "no database at {}; run without --no-backfill or run `greed backfill` first",
                        db_path.display()
                    ))
                } else {
                    GreedError::new("the database disappeared after the backfill")
                }
            })?;
        MarketData::load(&connection, &target.symbols, &needed)?
    };
    let bars_loaded = market.bar_count();
    let clock = Arc::new(SimulatedClock::new(range.start));
    let trace = options
        .trace
        .map(|path| (path, trace::TraceRecorder::new()));
    let mut platform = BacktestPlatform::new(clock.clone(), market, options.starting_cash)
        .with_costs(options.costs);
    if let Some((_, recorder)) = &trace {
        platform = platform.with_trace(recorder.clone());
    }
    let platform = Arc::new(platform);
    Ok(PreparedBacktest {
        config,
        config_path: options.config_path,
        range,
        symbols: target.symbols,
        platform,
        clock,
        starting_cash: options.starting_cash,
        bars_loaded,
        trace,
    })
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::clock::Clock;
    use crate::db::{bootstrap_at, stock_bars};
    use crate::fixture;
    use crate::platform::bar::time_frame::TimeFrame;
    use crate::platform::bar::Bar;
    use crate::platform::MockPlatform;
    use chrono::{Duration, TimeZone};
    use duckdb::Connection;
    use std::path::Path;
    use uuid::Uuid;

    fn options(config: &str, db_path: Option<PathBuf>) -> BacktestOptions {
        BacktestOptions {
            config_path: fixture::path(config),
            time_range: TimeRangeSpec {
                from: Some("2026-01-05".to_string()),
                to: Some("2026-01-06".to_string()),
                ..Default::default()
            },
            starting_cash: DEFAULT_STARTING_CASH,
            costs: TradingCosts::default(),
            is_simulated: false,
            db_path,
            trace: None,
            no_backfill: false,
        }
    }

    #[test]
    fn the_backfill_uses_the_live_account_unless_simulated() {
        assert!(!platform_args(false).is_simulated);
        assert!(platform_args(true).is_simulated);
        assert_eq!(platform_args(true).requests_per_minute, None);
    }

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 6, 1, 0, 0, 0).unwrap()
    }

    fn temp_db() -> PathBuf {
        let path = std::env::temp_dir().join(format!("greed_backtest_{}.duckdb", Uuid::new_v4()));
        bootstrap_at(&path).unwrap();
        path
    }

    fn no_platform(_: &Config) -> Result<Arc<dyn FinancialPlatform>, GreedError> {
        panic!("this test must not need a live platform")
    }

    #[tokio::test]
    async fn rejects_negative_or_non_finite_costs() {
        for costs in [
            TradingCosts {
                fee: -1.0,
                slippage_bps: 0.0,
            },
            TradingCosts {
                fee: f64::NAN,
                slippage_bps: 0.0,
            },
            TradingCosts {
                fee: 0.0,
                slippage_bps: -5.0,
            },
            TradingCosts {
                fee: 0.0,
                slippage_bps: f64::INFINITY,
            },
        ] {
            let mut opts = options("config_single_tactic.toml", None);
            opts.costs = costs;

            let result = prepare(opts, now(), no_platform, &Progress::quiet()).await;

            assert!(result.is_err(), "{costs:?}");
        }
    }

    #[tokio::test]
    async fn rejects_non_positive_starting_cash() {
        let mut opts = options("config_single_tactic.toml", None);
        opts.starting_cash = 0.0;

        assert!(prepare(opts, now(), no_platform, &Progress::quiet())
            .await
            .is_err());
    }

    #[tokio::test]
    async fn a_missing_database_is_backfilled_before_loading() {
        let path = std::env::temp_dir().join(format!("greed_nope_{}.duckdb", Uuid::new_v4()));
        let platform = Arc::new(MockPlatform::new());
        let for_factory = platform.clone();

        let prepared = prepare(
            options("config_single_tactic.toml", Some(path.clone())),
            now(),
            move |_| Ok(for_factory as Arc<dyn FinancialPlatform>),
            &Progress::quiet(),
        )
        .await
        .unwrap();

        assert!(!platform.bar_requests().is_empty());
        assert_eq!(prepared.bars_loaded, 0);
        assert!(path.exists());
        std::fs::remove_file(&path).ok();
    }

    #[tokio::test]
    async fn stored_data_is_loaded_without_a_live_platform() {
        let path = temp_db();
        let start = Utc.with_ymd_and_hms(2026, 1, 5, 0, 0, 0).unwrap();
        let end = Utc.with_ymd_and_hms(2026, 1, 7, 0, 0, 0).unwrap();
        let bars = vec![Bar {
            timestamp: Utc.with_ymd_and_hms(2026, 1, 5, 14, 30, 0).unwrap(),
            open: 1.0,
            high: 1.0,
            low: 1.0,
            close: 1.0,
            volume: 1,
        }];
        let mut connection = db::open_for_write(&path).unwrap();
        stock_bars::insert_chunk(
            &mut connection,
            &AssetSymbol::new("VTI"),
            &TimeFrame::OneMinute,
            &((start - Duration::days(35))..end),
            &bars,
        )
        .unwrap();
        drop(connection);

        let prepared = prepare(
            options("config_single_tactic.toml", Some(path.clone())),
            now(),
            no_platform,
            &Progress::quiet(),
        )
        .await
        .unwrap();

        assert_eq!(prepared.bars_loaded, 1);
        assert_eq!(prepared.symbols, vec![AssetSymbol::new("VTI")]);
        assert_eq!(prepared.clock.now(), prepared.range.start);
        std::fs::remove_file(&path).ok();
    }

    /// A config that buys 10% of equity in VTI on every tick and never sells.
    #[tokio::test]
    async fn no_backfill_simulates_over_what_is_stored_and_warns_about_gaps() {
        let db_path = temp_db();
        let mut opts = options("config_single_tactic.toml", Some(db_path.clone()));
        opts.no_backfill = true;
        let (progress, recorder) = Progress::recording(false);

        let prepared = prepare(opts, now(), no_platform, &progress).await.unwrap();

        assert_eq!(prepared.bars_loaded, 0);
        assert!(recorder
            .events()
            .iter()
            .any(|e| matches!(e, crate::progress::Event::Warning(_))));
        assert_eq!(row_count(&db_path, "stock_bars"), 0);
        assert_eq!(row_count(&db_path, "backfill_coverage"), 0);
        std::fs::remove_file(&db_path).ok();
    }

    #[tokio::test]
    async fn no_backfill_without_a_database_says_so_and_creates_nothing() {
        let db_path = std::env::temp_dir().join(format!("greed_absent_{}.duckdb", Uuid::new_v4()));
        let mut opts = options("config_single_tactic.toml", Some(db_path.clone()));
        opts.no_backfill = true;

        let error = match prepare(opts, now(), no_platform, &Progress::quiet()).await {
            Ok(_) => panic!("a missing database should stop a --no-backfill run"),
            Err(error) => error,
        };

        assert!(error.to_string().contains("no database at"), "{error}");
        assert!(!db_path.exists());
    }

    fn always_buy_config() -> PathBuf {
        let path = std::env::temp_dir().join(format!("greed_cfg_{}.toml", Uuid::new_v4()));
        std::fs::write(
            &path,
            r#"
interval = 60
platform = "alpaca"

[[tactics]]
name = "always"

[tactics.buy]
for = { stock = "$VTI" }
when = { always = true }
do = { buy_percent = 10 }

[tactics.sell]
for = { stock = "$VTI" }
when = { never = true }
do = { sell_all = true }
"#,
        )
        .unwrap();
        path
    }

    /// Minute bars 14:30..=15:30 on Monday 2026-01-05 at $100, then $110 from 15:00.
    fn seed_bars(db_path: &Path, range_start: DateTime<Utc>, range_end: DateTime<Utc>) {
        seed_bars_opening_above_close(db_path, range_start, range_end, 0.0);
    }

    /// Like `seed_bars`, with every bar opening `open_premium` above its close.
    fn seed_bars_opening_above_close(
        db_path: &Path,
        range_start: DateTime<Utc>,
        range_end: DateTime<Utc>,
        open_premium: f64,
    ) {
        let first = Utc.with_ymd_and_hms(2026, 1, 5, 14, 30, 0).unwrap();
        let switch = Utc.with_ymd_and_hms(2026, 1, 5, 15, 0, 0).unwrap();
        let bars: Vec<Bar> = (0..=60)
            .map(|minute| {
                let timestamp = first + Duration::minutes(minute);
                let price = if timestamp < switch { 100.0 } else { 110.0 };
                Bar {
                    timestamp,
                    open: price + open_premium,
                    high: price + open_premium,
                    low: price,
                    close: price,
                    volume: 1,
                }
            })
            .collect();
        let mut connection = db::open_for_write(db_path).unwrap();
        stock_bars::insert_chunk(
            &mut connection,
            &AssetSymbol::new("VTI"),
            &TimeFrame::OneMinute,
            &((range_start - Duration::days(35))..range_end),
            &bars,
        )
        .unwrap();
    }

    fn simulation_options(config_path: PathBuf, db_path: PathBuf) -> BacktestOptions {
        BacktestOptions {
            config_path,
            time_range: TimeRangeSpec {
                from: Some("2026-01-05 14:30".to_string()),
                to: Some("2026-01-05 15:30".to_string()),
                ..Default::default()
            },
            starting_cash: DEFAULT_STARTING_CASH,
            costs: TradingCosts::default(),
            is_simulated: false,
            db_path: Some(db_path),
            trace: None,
            no_backfill: false,
        }
    }

    fn row_count(path: &PathBuf, table: &str) -> i64 {
        Connection::open(path)
            .unwrap()
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .unwrap()
    }

    #[tokio::test]
    async fn simulation_trades_at_the_simulated_price_and_values_at_the_end() {
        let db_path = temp_db();
        let config_path = always_buy_config();
        let start = Utc.with_ymd_and_hms(2026, 1, 5, 14, 30, 0).unwrap();
        let end = Utc.with_ymd_and_hms(2026, 1, 5, 15, 30, 0).unwrap();
        seed_bars(&db_path, start, end);

        let prepared = prepare(
            simulation_options(config_path.clone(), db_path.clone()),
            now(),
            no_platform,
            &Progress::quiet(),
        )
        .await
        .unwrap();
        let result = simulate(prepared, &Progress::quiet()).await.unwrap();

        // Tick 1: 10% of $100,000 buys 100 shares at $100. When the price rises to $110, equity is
        // $101,000, so the 10% target is $10,100 against a $10,000 cost basis: one more $100 buy.
        // After that the position is on target, so every other tick trades nothing. Everything is
        // valued at $110 at the end: $101,000.
        assert_eq!(result.trade_count, 2);
        assert!(
            (result.final_value - 101_000.0).abs() < 1e-6,
            "{}",
            result.final_value
        );
        assert!((result.return_percent - 1.0).abs() < 1e-9);
        std::fs::remove_file(&db_path).ok();
        std::fs::remove_file(&config_path).ok();
    }

    #[tokio::test]
    async fn orders_fill_at_the_next_bars_open_not_the_decisions_close() {
        let start = Utc.with_ymd_and_hms(2026, 1, 5, 14, 30, 0).unwrap();
        let end = Utc.with_ymd_and_hms(2026, 1, 5, 15, 30, 0).unwrap();
        let mut finals = Vec::new();

        for premium in [0.0, 2.0] {
            let db_path = temp_db();
            let config_path = always_buy_config();
            seed_bars_opening_above_close(&db_path, start, end, premium);
            let prepared = prepare(
                simulation_options(config_path.clone(), db_path.clone()),
                now(),
                no_platform,
                &Progress::quiet(),
            )
            .await
            .unwrap();
            finals.push(
                simulate(prepared, &Progress::quiet())
                    .await
                    .unwrap()
                    .final_value,
            );
            std::fs::remove_file(&db_path).ok();
            std::fs::remove_file(&config_path).ok();
        }

        // The price rises during the run, so paying more at the open leaves fewer shares to
        // revalue: the result must depend on the open, not just the close.
        assert!(finals[1] < finals[0], "{finals:?}");
    }

    /// Buys VTI whenever it is under its 10% target and sells everything once the position is up
    /// `sell_gain_percent`.
    fn sell_on_gain_config(sell_gain_percent: f64) -> PathBuf {
        let path = std::env::temp_dir().join(format!("greed_cfg_{}.toml", Uuid::new_v4()));
        std::fs::write(
            &path,
            format!(
                r#"
interval = 60
platform = "alpaca"

[[tactics]]
name = "gain"

[tactics.buy]
for = {{ stock = "$VTI" }}
when = {{ always = true }}
do = {{ buy_percent = 10 }}

[tactics.sell]
for = {{ stock = "$VTI" }}
when = {{ gain_above_percent = {sell_gain_percent} }}
do = {{ sell_all = true }}
"#
            ),
        )
        .unwrap();
        path
    }

    /// How many sells the config makes over the seeded $100 to $110 (+10%) move.
    async fn sell_count(sell_gain_percent: f64) -> usize {
        let db_path = temp_db();
        let config_path = sell_on_gain_config(sell_gain_percent);
        let trace_path = std::env::temp_dir().join(format!("greed_trace_{}.json", Uuid::new_v4()));
        let start = Utc.with_ymd_and_hms(2026, 1, 5, 14, 30, 0).unwrap();
        let end = Utc.with_ymd_and_hms(2026, 1, 5, 15, 30, 0).unwrap();
        seed_bars(&db_path, start, end);
        let mut opts = simulation_options(config_path.clone(), db_path.clone());
        opts.trace = Some(trace_path.clone());

        let prepared = prepare(opts, now(), no_platform, &Progress::quiet())
            .await
            .unwrap();
        simulate(prepared, &Progress::quiet()).await.unwrap();

        let trace: BacktestTrace =
            serde_json::from_str(&std::fs::read_to_string(&trace_path).unwrap()).unwrap();
        std::fs::remove_file(&db_path).ok();
        std::fs::remove_file(&config_path).ok();
        std::fs::remove_file(&trace_path).ok();
        trace
            .events
            .iter()
            .filter(|event| event.side == trace::TraceSide::Sell)
            .count()
    }

    #[tokio::test]
    async fn a_gain_above_sell_fires_once_the_position_is_up_past_the_threshold() {
        // The seeded price rises 10%. A 5% threshold is crossed, so it sells; a 50% one never is.
        assert!(sell_count(5.0).await >= 1);
        assert_eq!(sell_count(50.0).await, 0);
    }

    #[tokio::test]
    async fn the_same_inputs_give_the_same_result() {
        let db_path = temp_db();
        let config_path = always_buy_config();
        let start = Utc.with_ymd_and_hms(2026, 1, 5, 14, 30, 0).unwrap();
        let end = Utc.with_ymd_and_hms(2026, 1, 5, 15, 30, 0).unwrap();
        seed_bars(&db_path, start, end);
        let mut results = Vec::new();

        for _ in 0..2 {
            let prepared = prepare(
                simulation_options(config_path.clone(), db_path.clone()),
                now(),
                no_platform,
                &Progress::quiet(),
            )
            .await
            .unwrap();
            results.push(simulate(prepared, &Progress::quiet()).await.unwrap());
        }

        assert_eq!(results[0], results[1]);
        std::fs::remove_file(&db_path).ok();
        std::fs::remove_file(&config_path).ok();
    }

    #[tokio::test]
    async fn simulation_never_writes_to_the_database() {
        let db_path = temp_db();
        let config_path = always_buy_config();
        let start = Utc.with_ymd_and_hms(2026, 1, 5, 14, 30, 0).unwrap();
        let end = Utc.with_ymd_and_hms(2026, 1, 5, 15, 30, 0).unwrap();
        seed_bars(&db_path, start, end);
        let tables = ["portfolio_status", "stock_bars", "backfill_coverage"];
        let before: Vec<i64> = tables.iter().map(|t| row_count(&db_path, t)).collect();

        let prepared = prepare(
            simulation_options(config_path.clone(), db_path.clone()),
            now(),
            no_platform,
            &Progress::quiet(),
        )
        .await
        .unwrap();
        simulate(prepared, &Progress::quiet()).await.unwrap();

        let after: Vec<i64> = tables.iter().map(|t| row_count(&db_path, t)).collect();
        assert_eq!(before, after);
        assert_eq!(row_count(&db_path, "portfolio_status"), 0);

        std::fs::remove_file(&db_path).ok();
        std::fs::remove_file(&config_path).ok();
    }

    #[tokio::test]
    async fn closed_market_stretches_are_skipped() {
        let db_path = temp_db();
        let config_path = always_buy_config();
        let start = Utc.with_ymd_and_hms(2026, 1, 5, 14, 30, 0).unwrap();
        // Two days long, but bars exist only for one hour on the first day.
        let end = Utc.with_ymd_and_hms(2026, 1, 7, 15, 30, 0).unwrap();
        seed_bars(&db_path, start, end);
        let mut opts = simulation_options(config_path.clone(), db_path.clone());
        opts.time_range.to = Some("2026-01-07 15:30".to_string());

        let prepared = prepare(opts, now(), no_platform, &Progress::quiet())
            .await
            .unwrap();
        let result = simulate(prepared, &Progress::quiet()).await.unwrap();

        // The overnight and second day have no bars, so no extra trades happen and the position
        // is still valued at the last close.
        assert_eq!(result.trade_count, 2);
        assert!(
            (result.final_value - 101_000.0).abs() < 1e-6,
            "{}",
            result.final_value
        );
        std::fs::remove_file(&db_path).ok();
        std::fs::remove_file(&config_path).ok();
    }

    #[tokio::test]
    async fn strategy_file_configs_simulate_without_a_live_platform() {
        let db_path = temp_db();
        let for_factory = Arc::new(MockPlatform::new());

        let prepared = prepare(
            BacktestOptions {
                config_path: fixture::path("config_strategic.toml"),
                time_range: TimeRangeSpec {
                    from: Some("2026-01-05".to_string()),
                    to: Some("2026-01-06".to_string()),
                    ..Default::default()
                },
                starting_cash: DEFAULT_STARTING_CASH,
                costs: TradingCosts::default(),
                is_simulated: false,
                db_path: Some(db_path.clone()),
                trace: None,
                no_backfill: false,
            },
            now(),
            move |_| Ok(for_factory as Arc<dyn FinancialPlatform>),
            &Progress::quiet(),
        )
        .await
        .unwrap();
        let result = simulate(prepared, &Progress::quiet()).await.unwrap();

        // No stored bars means nothing ever trades, and the account is untouched.
        assert_eq!(result.trade_count, 0);
        assert_eq!(result.final_value, DEFAULT_STARTING_CASH);
        std::fs::remove_file(&db_path).ok();
    }

    #[tokio::test]
    async fn a_trace_records_trades_with_their_tactic_and_daily_equity() {
        let db_path = temp_db();
        let config_path = always_buy_config();
        let trace_path = std::env::temp_dir().join(format!("greed_trace_{}.json", Uuid::new_v4()));
        let start = Utc.with_ymd_and_hms(2026, 1, 5, 14, 30, 0).unwrap();
        let end = Utc.with_ymd_and_hms(2026, 1, 5, 15, 30, 0).unwrap();
        seed_bars(&db_path, start, end);
        let mut opts = simulation_options(config_path.clone(), db_path.clone());
        opts.trace = Some(trace_path.clone());

        let prepared = prepare(opts, now(), no_platform, &Progress::quiet())
            .await
            .unwrap();
        let result = simulate(prepared, &Progress::quiet()).await.unwrap();

        let trace: BacktestTrace =
            serde_json::from_str(&std::fs::read_to_string(&trace_path).unwrap()).unwrap();
        assert_eq!(trace.summary.trade_count, result.trade_count);
        assert_eq!(trace.summary.final_value, result.final_value);
        assert_eq!(trace.summary.starting_cash, DEFAULT_STARTING_CASH);
        assert_eq!(trace.events.len(), 2);
        let first = &trace.events[0];
        assert_eq!(first.symbol, "VTI");
        assert_eq!(first.tactic.as_deref(), Some("always"));
        assert_eq!(first.price, Some(100.0));
        assert_eq!(first.quantity, Some(100.0));
        assert_eq!(first.cash_after, 90_000.0);
        assert_eq!(first.equity_after, 100_000.0);
        // One snapshot for the single simulated day, plus the end.
        assert_eq!(trace.equity.len(), 2);
        assert_eq!(trace.equity.last().unwrap().time, end);
        std::fs::remove_file(&db_path).ok();
        std::fs::remove_file(&config_path).ok();
        std::fs::remove_file(&trace_path).ok();
    }

    #[tokio::test]
    async fn the_trace_and_summary_state_the_assumptions_used() {
        let db_path = temp_db();
        let config_path = always_buy_config();
        let trace_path = std::env::temp_dir().join(format!("greed_trace_{}.json", Uuid::new_v4()));
        let start = Utc.with_ymd_and_hms(2026, 1, 5, 14, 30, 0).unwrap();
        let end = Utc.with_ymd_and_hms(2026, 1, 5, 15, 30, 0).unwrap();
        seed_bars(&db_path, start, end);
        let mut opts = simulation_options(config_path.clone(), db_path.clone());
        opts.trace = Some(trace_path.clone());
        opts.costs = TradingCosts {
            fee: 1.5,
            slippage_bps: 10.0,
        };

        let prepared = prepare(opts, now(), no_platform, &Progress::quiet())
            .await
            .unwrap();
        let result = simulate(prepared, &Progress::quiet()).await.unwrap();

        let trace: BacktestTrace =
            serde_json::from_str(&std::fs::read_to_string(&trace_path).unwrap()).unwrap();
        let assumptions = &trace.assumptions;
        assert_eq!(assumptions.fill_rule, "next bar open");
        assert_eq!(assumptions.fee, 1.5);
        assert_eq!(assumptions.slippage_bps, 10.0);
        assert_eq!(assumptions.starting_cash, DEFAULT_STARTING_CASH);
        assert_eq!(assumptions.market_closed_skip_minutes, 15);
        assert_eq!(assumptions.unfilled_orders.len(), result.unfilled_orders);
        assert!(trace.events[0].fee == Some(1.5));
        let text = result.to_string();
        assert!(text.contains("fee $1.50, slippage 10 bps"), "{text}");
        std::fs::remove_file(&db_path).ok();
        std::fs::remove_file(&config_path).ok();
        std::fs::remove_file(&trace_path).ok();
    }

    #[tokio::test]
    async fn an_unknown_trace_extension_fails_before_any_data_work() {
        let mut opts = options("config_single_tactic.toml", None);
        opts.trace = Some(PathBuf::from("out.txt"));

        assert!(prepare(opts, now(), no_platform, &Progress::quiet())
            .await
            .is_err());
    }

    async fn three_month_run(verbose: bool) -> Vec<crate::progress::Event> {
        let db_path = temp_db();
        let config_path = always_buy_config();
        let first = Utc.with_ymd_and_hms(2026, 1, 5, 14, 30, 0).unwrap();
        let end = Utc.with_ymd_and_hms(2026, 3, 5, 14, 35, 0).unwrap();
        let bars: Vec<Bar> = [(1, 5), (2, 5), (3, 5)]
            .iter()
            .flat_map(|&(month, day)| {
                (0..2).map(move |minute| {
                    let timestamp = Utc
                        .with_ymd_and_hms(2026, month, day, 14, 30 + minute, 0)
                        .unwrap();
                    Bar {
                        timestamp,
                        open: 100.0,
                        high: 100.0,
                        low: 100.0,
                        close: 100.0,
                        volume: 1,
                    }
                })
            })
            .collect();
        let mut connection = db::open_for_write(&db_path).unwrap();
        stock_bars::insert_chunk(
            &mut connection,
            &AssetSymbol::new("VTI"),
            &TimeFrame::OneMinute,
            &((first - Duration::days(35))..end),
            &bars,
        )
        .unwrap();
        drop(connection);
        let mut opts = simulation_options(config_path.clone(), db_path.clone());
        opts.time_range = TimeRangeSpec {
            from: Some("2026-01-05 14:30".to_string()),
            to: Some("2026-03-05 14:35".to_string()),
            ..Default::default()
        };
        let (progress, recorder) = Progress::recording(verbose);

        let prepared = prepare(opts, now(), no_platform, &progress).await.unwrap();
        simulate(prepared, &progress).await.unwrap();

        std::fs::remove_file(&db_path).ok();
        std::fs::remove_file(&config_path).ok();
        recorder.events()
    }

    #[tokio::test]
    async fn one_month_event_is_reported_per_simulated_month() {
        use crate::progress::{Event, MonthDetail};

        let events = three_month_run(false).await;

        let months: Vec<_> = events
            .iter()
            .filter_map(|e| match e {
                Event::Month(m) => Some(m),
                _ => None,
            })
            .collect();
        assert_eq!(months.len(), 3, "{events:?}");
        let labels: Vec<String> = months
            .iter()
            .map(|m| m.month.format("%Y-%m").to_string())
            .collect();
        assert_eq!(labels, vec!["2026-01", "2026-02", "2026-03"]);
        assert!(months
            .iter()
            .all(|m| matches!(m.detail, MonthDetail::Simulated { .. })));
        // The always-buy rule trades once, in January.
        assert!(matches!(
            months[0].detail,
            MonthDetail::Simulated { trades: 1, .. }
        ));
    }

    #[tokio::test]
    async fn phases_are_announced_in_order() {
        use crate::progress::{Event, Phase};

        let events = three_month_run(false).await;

        let phases: Vec<_> = events
            .iter()
            .filter_map(|e| match e {
                Event::Phase(p) => Some(p.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(
            phases,
            vec![
                Phase::CheckingCoverage,
                Phase::LoadingData,
                Phase::Simulating
            ]
        );
    }

    #[tokio::test]
    async fn tick_events_appear_only_when_verbose() {
        use crate::progress::Event;
        let is_tick = |e: &Event| matches!(e, Event::Tick(_));

        let quiet = three_month_run(false).await;
        let loud = three_month_run(true).await;

        assert!(!quiet.iter().any(is_tick));
        assert!(loud.iter().filter(|e| is_tick(e)).count() >= 6);
    }

    #[tokio::test]
    async fn a_zero_interval_is_rejected_before_any_work() {
        let path = std::env::temp_dir().join(format!("greed_cfg_{}.toml", Uuid::new_v4()));
        std::fs::write(&path, "interval = 0\nplatform = \"alpaca\"\n").unwrap();

        let result = prepare(
            simulation_options(path.clone(), std::env::temp_dir().join("unused.duckdb")),
            now(),
            no_platform,
            &Progress::quiet(),
        )
        .await;

        assert!(result.is_err());
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn result_display_shows_the_final_value() {
        let range = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap()
            ..Utc.with_ymd_and_hms(2026, 2, 1, 0, 0, 0).unwrap();

        let text = BacktestResult::new(range, 100_000.0, 105_000.0, 3, 0, TradingCosts::default())
            .to_string();

        assert!(text.contains("trades:        3"), "{text}");
        assert!(text.contains("+5.00%"), "{text}");
        assert!(text.ends_with("Final value: $105000.00"), "{text}");
    }
}
