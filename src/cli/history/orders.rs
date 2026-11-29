use crate::cli::history::output_format::OutputFormatArgs;
use crate::cli::history::range::HistoryRangeArgs;
use clap::Args;
use greed::asset::AssetSymbol;
use std::path::PathBuf;

/// Arguments for `greed history orders`, which reads orders greed recorded in its database. Not to
/// be confused with `greed orders`, which asks the broker for its recent orders.
#[derive(Args, Debug)]
pub struct OrdersHistoryArgs {
    /// Asset symbols to filter to; omit to include all symbols.
    #[arg(value_name = "SYMBOLS")]
    pub symbols: Vec<AssetSymbol>,
    #[command(flatten)]
    pub history_range: HistoryRangeArgs,
    #[command(flatten)]
    pub output_format: OutputFormatArgs,
    /// Override the path to the DuckDB database file. Defaults to "greed.duckdb" in the current directory.
    #[arg(long, value_name = "PATH")]
    pub db_path: Option<PathBuf>,
}

#[cfg(test)]
mod test {
    use crate::cli::history::HistoryCommand;
    use crate::cli::{Cli, Command};
    use clap::Parser;
    use greed::asset::AssetSymbol;
    use greed::output_format::OutputFormat;

    fn parse(args: &[&str]) -> super::OrdersHistoryArgs {
        let cli = Cli::try_parse_from(args).expect("should parse");
        let Command::History(history_args) = cli.command else {
            panic!("expected History command");
        };
        let HistoryCommand::Orders(args) = history_args.command else {
            panic!("expected Orders subcommand");
        };
        args
    }

    #[test]
    fn parses_with_no_symbols_defaults_to_empty_filter() {
        let args = parse(&["greed", "history", "orders"]);

        assert_eq!(args.symbols, Vec::<AssetSymbol>::new());
        assert!(args.history_range.days.is_none());
        assert_eq!(args.output_format.format, OutputFormat::Text);
    }

    #[test]
    fn parses_symbols_range_and_format() {
        let args = parse(&[
            "greed", "history", "orders", "VTI", "AAPL", "--days", "3", "--format", "json",
        ]);

        assert_eq!(
            args.symbols,
            vec![AssetSymbol::new("VTI"), AssetSymbol::new("AAPL")]
        );
        assert_eq!(args.history_range.days, Some(3));
        assert_eq!(args.output_format.format, OutputFormat::Json);
    }

    #[test]
    fn parses_db_path_override() {
        let args = parse(&["greed", "history", "orders", "--db-path", "other.duckdb"]);

        assert_eq!(args.db_path, Some("other.duckdb".into()));
    }
}
