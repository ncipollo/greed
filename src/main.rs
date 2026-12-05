use chrono::Utc;
use clap::{CommandFactory, Parser};
use log::LevelFilter;
use simplelog::{ColorChoice, CombinedLogger, Config, ConfigBuilder, TermLogger, TerminalMode};
use std::sync::Arc;

use greed::backfill::{backfill, BackfillOutcome};
use greed::backtest;
use greed::error::GreedError;
use greed::history_range::HistoryRange;
use greed::platform::args::PlatformArgs;
use greed::progress::Progress;
use greed::template;
use greed::{
    analyze_stocks, fetch_order_history, fetch_portfolio_status_history, fetch_price_history,
    fetch_quote, fetch_recent_orders, fetch_slippage_history, fetch_status, greed_loop,
    greed_server_loop,
};

use crate::cli::history::HistoryCommand;
use crate::cli::progress::StderrReporter;
use crate::cli::{Cli, Command};

mod cli;

fn main() {
    let config = create_log_config();
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async { async_main(config).await });
}

async fn async_main(log_config: Config) {
    let cli = Cli::parse();
    let command = cli.command;
    match command {
        Command::History(args) => match args.command {
            HistoryCommand::Status(status_args) => {
                let history_range = HistoryRange::from(&status_args.history_range);
                let range = history_range
                    .resolve(Utc::now())
                    .expect("failed to resolve history range");
                fetch_portfolio_status_history(
                    range,
                    status_args.interval,
                    status_args.output_format.format,
                    status_args.db_path,
                )
                .await
                .expect("status history fetch failed");
            }
            HistoryCommand::Prices(prices_args) => {
                let history_range = HistoryRange::from(&prices_args.history_range);
                let range = history_range
                    .resolve(Utc::now())
                    .expect("failed to resolve history range");
                fetch_price_history(
                    &prices_args.symbols,
                    range,
                    prices_args.interval,
                    prices_args.output_format.format,
                    prices_args.db_path,
                )
                .await
                .expect("quote history fetch failed");
            }
            HistoryCommand::Orders(orders_args) => {
                let history_range = HistoryRange::from(&orders_args.history_range);
                let range = history_range
                    .resolve(Utc::now())
                    .expect("failed to resolve history range");
                fetch_order_history(
                    &orders_args.symbols,
                    range,
                    orders_args.output_format.format,
                    orders_args.db_path,
                )
                .await
                .expect("order history fetch failed");
            }
            HistoryCommand::Slippage(slippage_args) => {
                let history_range = HistoryRange::from(&slippage_args.history_range);
                let range = history_range
                    .resolve(Utc::now())
                    .expect("failed to resolve history range");
                fetch_slippage_history(
                    &slippage_args.symbols,
                    range,
                    slippage_args.output_format.format,
                    slippage_args.db_path,
                )
                .await
                .expect("slippage history fetch failed");
            }
        },
        Command::Backfill(args) => {
            setup_logging(log_config, LevelFilter::Info);
            let progress = Progress::new(Arc::new(StderrReporter), args.verbose);
            let report = backfill(args.into(), &progress)
                .await
                .expect("backfill failed");
            println!("{report}");
            // The other windows were saved; still tell scripts the data is incomplete.
            if matches!(&report, BackfillOutcome::Fetched(r) if r.failed_windows() > 0) {
                std::process::exit(1);
            }
        }
        Command::Backtest(args) => {
            setup_logging(log_config, backtest_log_level(args.verbose));
            let progress = Progress::new(Arc::new(StderrReporter), args.verbose);
            let result = backtest::run(args.into(), &progress)
                .await
                .expect("backtest failed");
            println!("{result}");
        }
        Command::Info(args) => {
            print!("{}", cli::info::render(args.topic));
        }
        Command::Init(args) => {
            generate_config_template(args)
                .await
                .expect("config template generation failed");
        }

        Command::Analyze(args) => {
            analyze_stocks(
                &args.symbols,
                &args.platform_type,
                PlatformArgs::from(&args),
            )
            .await
            .expect("stock analysis failed");
        }
        Command::Orders(args) => {
            fetch_recent_orders(PlatformArgs::from(&args), &args.platform_type)
                .await
                .expect("status fetch failed");
        }
        Command::Quote(args) => {
            fetch_quote(
                &args.symbols,
                &args.platform_type,
                PlatformArgs::from(&args),
            )
            .await
            .expect("quote fetch failed");
        }
        Command::Run(args) => {
            setup_logging(log_config, LevelFilter::Info);
            let result = greed_loop(args.into()).await;
            if let Err(e) = result {
                panic!("{}", e);
            }
        }
        Command::Server(args) => {
            setup_logging(log_config, LevelFilter::Info);
            let addr = std::net::SocketAddr::new(args.host, args.port);
            let result = greed_server_loop(args.into(), addr).await;
            if let Err(e) = result {
                panic!("{}", e);
            }
        }
        Command::Status(args) => {
            let platform_args = PlatformArgs::from(&args);
            fetch_status(platform_args, &args.platform_type, args.full)
                .await
                .expect("status fetch failed");
        }
        Command::Completions { shell } => {
            shell.generate(&mut Cli::command(), &mut std::io::stdout());
        }
    }
}

async fn generate_config_template(args: cli::init::InitArgs) -> Result<(), GreedError> {
    use cli::init::InitConfigType;

    let (tmpl, filename) = match args.config_type {
        InitConfigType::Greed => (template::greed_config_template(), "greed.toml"),
        InitConfigType::Strategy => (template::strategy_config_template(), "strategy.toml"),
        InitConfigType::Agent => (template::agent_config_template(), "agent.toml"),
    };

    let output_path = match args.path {
        Some(p) if p.is_dir() => p.join(filename),
        Some(p) => p,
        None => std::env::current_dir()?.join(filename),
    };

    tokio::fs::write(&output_path, tmpl).await?;
    println!("Wrote template to {}", output_path.display());
    Ok(())
}

fn create_log_config() -> Config {
    ConfigBuilder::new()
        .set_time_offset_to_local()
        .expect("failed to use local time for logs")
        .build()
}

fn setup_logging(config: Config, level: LevelFilter) {
    CombinedLogger::init(vec![TermLogger::new(
        level,
        config,
        TerminalMode::Mixed,
        ColorChoice::Auto,
    )])
    .expect("Failed to initialize logger")
}

/// A year of simulation would print hundreds of thousands of log lines, so `backtest` logs
/// nothing unless `--verbose` is given. Progress and the result are not log output, and a failed
/// run still reports its error through the `expect` in `main`.
fn backtest_log_level(verbose: bool) -> LevelFilter {
    if verbose {
        LevelFilter::Info
    } else {
        LevelFilter::Off
    }
}

#[cfg(test)]
mod test {
    use super::backtest_log_level;
    use log::LevelFilter;

    #[test]
    fn backtest_logs_nothing_unless_verbose() {
        assert_eq!(backtest_log_level(false), LevelFilter::Off);
        assert_eq!(backtest_log_level(true), LevelFilter::Info);
    }
}
