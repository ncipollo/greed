//! A serial queue for long-running backfill and backtest jobs.
//!
//! The server enqueues a job and hands back its [`JobId`]; callers poll [`JobQueue::status`] for
//! how it is doing. One worker runs one job at a time, so backfills never contend for DuckDB's
//! single writer. Finished results stay readable for about 24 hours.

mod progress;
mod queue;
mod status;

pub use queue::{Job, JobFuture, JobQueue, DEFAULT_RESULT_TTL};
pub use status::{JobId, JobOutput, JobStatus};
