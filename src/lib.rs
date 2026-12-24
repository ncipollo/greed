use crate::analysis::AssetAnalyzer;
use crate::asset::AssetSymbol;
use crate::config::platform::PlatformType;
use crate::error::GreedError;
use crate::interval::RollupInterval;
use crate::output_format::OutputFormat;
use crate::platform::args::PlatformArgs;
use crate::platform::quote::Quote;
use crate::platform::FinancialPlatform;
use crate::run::{GreedRunner, GreedRunnerArgs};
use crate::slippage_report::{SlippageReport, SlippageStats};
use chrono::{DateTime, Utc};
use comfy_table::Table;
use std::net::SocketAddr;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;

mod activity;
mod analysis;
mod assert;
pub mod asset;
pub mod backfill;
pub mod backtest;
mod bool;
pub mod clock;
pub mod config;
mod date;
mod db;
mod enum_display;
pub mod error;
mod fixture;
mod float;
pub mod history_range;
pub mod info;
pub mod interval;
mod interval_set;
pub mod jobs;
mod num;
pub mod output_format;
mod pager;
pub mod platform;
pub mod progress;
mod rate_limiter;
pub mod run;
pub mod server;
mod slippage_report;
mod statistics;
mod strategy;
mod tactic;
pub mod template;
pub mod time_range;
mod trading_days;

pub async fn greed_loop(args: GreedRunnerArgs) -> Result<(), GreedError> {
    let db_path = db::prepare_for_run(
        &args.config_path,
        args.db_path.as_deref(),
        args.record_history,
    )
    .await?;
    let mut runner = GreedRunner::from_args(args, db_path).await?;
    runner.run_loop().await;
    Ok(())
}

/// Runs the greed loop and the HTTP API concurrently, so other processes can
/// observe/interact with this instance instead of starting a second,
/// lock-contending CLI invocation.
pub async fn greed_server_loop(args: GreedRunnerArgs, addr: SocketAddr) -> Result<(), GreedError> {
    let db_path = db::prepare_for_run(
        &args.config_path,
        args.db_path.as_deref(),
        args.record_history,
    )
    .await?;
    let is_simulated = args.is_simulated;
    let config_path = args.config_path.clone();

    let (mut runner, platform_type, platform) =
        GreedRunner::from_args_with_platform(args, db_path.clone()).await?;
    let state = Arc::new(
        server::AppState::new(platform_type, is_simulated, platform, db_path)
            .with_config_path(config_path),
    );

    // try_join! short-circuits on the first Err; run_loop() never resolves under
    // normal operation, so this effectively exits only if the HTTP server fails.
    tokio::try_join!(
        async {
            runner.run_loop().await;
            Ok::<(), GreedError>(())
        },
        server::serve(state, addr),
    )?;
    Ok(())
}

pub async fn fetch_quote(
    assets: &[AssetSymbol],
    platform_type: &PlatformType,
    platform_args: PlatformArgs,
) -> Result<(), GreedError> {
    print_price_explainer();
    let platform = platform::for_type(platform_type, platform_args)?;
    let quotes = fetch_quote_data(assets, &platform).await?;
    for quote in quotes {
        println!("{}", quote)
    }
    Ok(())
}

/// Fetches the latest quotes for `symbols` from `platform`. Shared by the
/// `greed quote` CLI command (`fetch_quote` above) and the `/quote` HTTP
/// handler, so both "view" entry points go through a single call site into
/// `FinancialPlatform::latest_quotes`.
pub async fn fetch_quote_data(
    symbols: &[AssetSymbol],
    platform: &Arc<dyn FinancialPlatform>,
) -> Result<Vec<Quote>, GreedError> {
    platform.latest_quotes(symbols).await
}

pub async fn fetch_recent_orders(
    platform_args: PlatformArgs,
    platform_type: &PlatformType,
) -> Result<(), GreedError> {
    let platform = platform::for_type(platform_type, platform_args)?;
    let orders = platform.recent_orders().await?;
    println!("Recent Orders:");
    for order in orders {
        println!("-- {}", order.display_with_time_zone(&chrono::Local))
    }
    Ok(())
}

pub async fn fetch_status(
    platform_args: PlatformArgs,
    platform_type: &PlatformType,
    show_full_status: bool,
) -> Result<(), GreedError> {
    let platform = platform::for_type(platform_type, platform_args)?;
    let status = platform::status::fetch(&*platform, show_full_status).await?;

    println!("Account Info: {}", status.account);
    if let Some(positions) = &status.positions {
        println!("Open Positions:");
        for position in positions {
            println!("-- {}", position);
        }
    }
    if let Some(orders) = &status.orders {
        println!("Open Orders:");
        for order in orders {
            println!("-- {}", order);
        }
    }
    Ok(())
}

pub async fn fetch_portfolio_status_history(
    range: Range<DateTime<Utc>>,
    interval: Option<RollupInterval>,
    format: OutputFormat,
    db_path: Option<PathBuf>,
) -> Result<(), GreedError> {
    let path = db::path_for_override(db_path.as_deref());
    match interval {
        Some(interval) => {
            let rollups = match db::open_read_only_with_retry(&path).await? {
                Some(connection) => {
                    db::portfolio_status::select_rollup_in_range(&connection, range, &interval)?
                }
                None => Vec::new(),
            };
            match format {
                OutputFormat::Text => {
                    for rollup in rollups {
                        println!("{}", rollup);
                    }
                }
                OutputFormat::Json => {
                    println!("{}", serde_json::to_string_pretty(&rollups)?);
                }
            }
        }
        None => {
            let records = match db::open_read_only_with_retry(&path).await? {
                Some(connection) => db::portfolio_status::select_in_range(&connection, range)?,
                None => Vec::new(),
            };
            match format {
                OutputFormat::Text => {
                    for record in records {
                        println!("{}", record);
                    }
                }
                OutputFormat::Json => {
                    println!("{}", serde_json::to_string_pretty(&records)?);
                }
            }
        }
    }
    Ok(())
}

/// Prints recorded price history (the minute bars in `stock_bars`), either raw or rolled up into
/// OHLCV bars per `interval`.
pub async fn fetch_price_history(
    symbols: &[AssetSymbol],
    range: Range<DateTime<Utc>>,
    interval: Option<RollupInterval>,
    format: OutputFormat,
    db_path: Option<PathBuf>,
) -> Result<(), GreedError> {
    let path = db::path_for_override(db_path.as_deref());
    match interval {
        Some(interval) => {
            let rollups = match db::open_read_only_with_retry(&path).await? {
                Some(connection) => {
                    db::stock_bars::select_rollup_in_range(&connection, range, &interval)?
                        .into_iter()
                        .filter(|r| matches_symbol_filter(symbols, &r.symbol))
                        .collect()
                }
                None => Vec::new(),
            };
            match format {
                OutputFormat::Text => {
                    let mut table = Table::new();
                    table
                        .set_header(["Bucket", "Symbol", "Open", "High", "Low", "Close", "Volume"]);
                    for rollup in rollups {
                        table.add_row([
                            rollup.bucket.format("%Y-%m-%d %H:%M:%S UTC").to_string(),
                            rollup.symbol.to_string(),
                            format!("{:.2}", rollup.open),
                            format!("{:.2}", rollup.high),
                            format!("{:.2}", rollup.low),
                            format!("{:.2}", rollup.close),
                            rollup.volume.to_string(),
                        ]);
                    }
                    println!("{table}");
                }
                OutputFormat::Json => {
                    println!("{}", serde_json::to_string_pretty(&rollups)?);
                }
            }
        }
        None => {
            let bars = match db::open_read_only_with_retry(&path).await? {
                Some(connection) => db::stock_bars::select_in_range(&connection, range)?
                    .into_iter()
                    .filter(|b| matches_symbol_filter(symbols, &b.symbol))
                    .collect(),
                None => Vec::new(),
            };
            match format {
                OutputFormat::Text => {
                    let mut table = Table::new();
                    table.set_header(["Time", "Symbol", "Open", "High", "Low", "Close", "Volume"]);
                    for bar in bars {
                        table.add_row([
                            bar.time
                                .with_timezone(&chrono::Local)
                                .format("%Y-%m-%d %H:%M")
                                .to_string(),
                            bar.symbol.to_string(),
                            format!("{:.2}", bar.open),
                            format!("{:.2}", bar.high),
                            format!("{:.2}", bar.low),
                            format!("{:.2}", bar.close),
                            bar.volume.to_string(),
                        ]);
                    }
                    println!("{table}");
                }
                OutputFormat::Json => {
                    println!("{}", serde_json::to_string_pretty(&bars)?);
                }
            }
        }
    }
    Ok(())
}

/// Prints the orders greed recorded when it placed them (the `orders` table), with fills and
/// slippage, filtered by time range and optionally by symbol. This reads the local database; for
/// the broker's own view of recent orders see `fetch_recent_orders`.
pub async fn fetch_order_history(
    symbols: &[AssetSymbol],
    range: Range<DateTime<Utc>>,
    format: OutputFormat,
    db_path: Option<PathBuf>,
) -> Result<(), GreedError> {
    let path = db::path_for_override(db_path.as_deref());
    let records = match db::open_read_only_with_retry(&path).await? {
        Some(connection) => db::orders::select_in_range(&connection, range)?
            .into_iter()
            .filter(|r| matches_symbol_filter(symbols, &AssetSymbol::from(r.symbol.as_str())))
            .collect(),
        None => Vec::new(),
    };
    match format {
        OutputFormat::Text => {
            let mut table = Table::new();
            table.set_header([
                "Submitted",
                "Symbol",
                "Side",
                "Type",
                "Amount",
                "Status",
                "Filled",
                "Reference",
                "Fill price",
                "Slippage (bps)",
            ]);
            for record in records {
                table.add_row(record.table_row());
            }
            println!("{table}");
        }
        OutputFormat::Json => {
            println!("{}", serde_json::to_string_pretty(&records)?);
        }
    }
    Ok(())
}

/// Prints the mean and median slippage, in basis points, of the orders greed recorded, overall and
/// per symbol, filtered by time range and optionally by symbol. A missing database reads as no
/// orders.
pub async fn fetch_slippage_history(
    symbols: &[AssetSymbol],
    range: Range<DateTime<Utc>>,
    format: OutputFormat,
    db_path: Option<PathBuf>,
) -> Result<(), GreedError> {
    let path = db::path_for_override(db_path.as_deref());
    let records: Vec<_> = match db::open_read_only_with_retry(&path).await? {
        Some(connection) => db::orders::select_in_range(&connection, range)?
            .into_iter()
            .filter(|r| matches_symbol_filter(symbols, &AssetSymbol::from(r.symbol.as_str())))
            .collect(),
        None => Vec::new(),
    };
    let report = SlippageReport::from_records(&records);
    match format {
        OutputFormat::Text => print_slippage_report(&report),
        OutputFormat::Json => println!("{}", serde_json::to_string_pretty(&report)?),
    }
    Ok(())
}

fn print_slippage_report(report: &SlippageReport) {
    println!("slippage in basis points; positive = fill was worse than the quote at submission");
    let mut table = Table::new();
    table.set_header(["Symbol", "Orders", "Mean (bps)", "Median (bps)"]);
    let stats_row = |symbol: &str, stats: &SlippageStats| {
        [
            symbol.to_string(),
            stats.orders.to_string(),
            format!("{:.2}", stats.mean_bps),
            format!("{:.2}", stats.median_bps),
        ]
    };
    if let Some(overall) = &report.overall {
        table.add_row(stats_row("All", overall));
    }
    for entry in &report.by_symbol {
        table.add_row(stats_row(&entry.symbol, &entry.stats));
    }
    println!("{table}");
    if report.excluded_orders > 0 {
        println!(
            "{} orders left out: no slippage calculated (not filled, still open, or no reference price)",
            report.excluded_orders
        );
    }
}

fn matches_symbol_filter(symbols: &[AssetSymbol], symbol: &AssetSymbol) -> bool {
    symbols.is_empty() || symbols.contains(symbol)
}

fn print_price_explainer() {
    println!("ask price = lowest price where someone is willing to sell a share");
    println!("bid price = highest price someone is willing to pay for a share");
    println!("-----------");
}

pub async fn analyze_stocks(
    assets: &Vec<AssetSymbol>,
    platform_type: &PlatformType,
    platform_args: PlatformArgs,
) -> Result<(), GreedError> {
    let platform = platform::for_type(platform_type, platform_args)?;
    let analyzer = AssetAnalyzer::new(platform);
    let bars_by_symbol = analyzer.analyze_bars(assets).await?;
    for symbol in assets {
        let analysis = bars_by_symbol
            .get(symbol)
            .ok_or(GreedError::new("missing bars"))?;
        println!("{}", analysis.bars)
    }
    Ok(())
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn matches_symbol_filter_empty_list_matches_everything() {
        assert!(matches_symbol_filter(&[], &AssetSymbol::new("VTI")));
    }

    #[test]
    fn matches_symbol_filter_matches_listed_symbol() {
        let symbols = vec![AssetSymbol::new("VTI"), AssetSymbol::new("AAPL")];
        assert!(matches_symbol_filter(&symbols, &AssetSymbol::new("VTI")));
    }

    #[test]
    fn matches_symbol_filter_rejects_unlisted_symbol() {
        let symbols = vec![AssetSymbol::new("AAPL")];
        assert!(!matches_symbol_filter(&symbols, &AssetSymbol::new("VTI")));
    }
}
