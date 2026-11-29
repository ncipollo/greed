use crate::cli::history::orders::OrdersHistoryArgs;
use crate::cli::history::prices::PricesArgs;
use crate::cli::history::slippage::SlippageHistoryArgs;
use crate::cli::history::status::StatusHistoryArgs;
use clap::{Args, Subcommand};

mod orders;
mod output_format;
mod prices;
mod range;
mod slippage;
mod status;

#[derive(Args, Debug)]
pub struct HistoryArgs {
    #[command(subcommand)]
    pub command: HistoryCommand,
}

#[derive(Subcommand, Debug)]
pub enum HistoryCommand {
    #[command(about = "Fetch historic portfolio status")]
    Status(StatusHistoryArgs),
    #[command(about = "Fetch historic stock prices (minute bars)")]
    Prices(PricesArgs),
    #[command(about = "Fetch orders greed recorded when it placed them, with fills and slippage")]
    Orders(OrdersHistoryArgs),
    #[command(
        about = "Summarize mean and median slippage of recorded orders, overall and per symbol"
    )]
    Slippage(SlippageHistoryArgs),
}
