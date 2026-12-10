mod analyze;
mod backfill;
mod backtest;
mod history;
mod init;
mod jobs;
mod orders;
mod ping;
mod quote;
mod routes;
mod server_info;
mod status;

pub use analyze::analyze_handler;
pub use backfill::backfill_handler;
#[cfg(test)]
pub(crate) use backfill::BackfillBody;
pub use backtest::backtest_handler;
#[cfg(test)]
pub(crate) use backtest::BacktestBody;
pub(crate) use backtest::BacktestLinks;
pub use history::{
    orders_history_handler, prices_history_handler, slippage_history_handler,
    status_history_handler,
};
pub use init::init_handler;
pub use jobs::job_handler;
pub use orders::orders_handler;
pub use ping::ping_handler;
pub use quote::quote_handler;
pub use routes::routes_handler;
pub use server_info::server_info_handler;
pub use status::status_handler;
