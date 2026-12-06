use crate::jobs::{JobId, JobStatus};
use crate::server::error::ApiError;
use crate::server::state::AppState;
use axum::extract::{Path, State};
use axum::Json;
use std::sync::Arc;

/// Reports how a queued backfill or backtest is doing: pending (with its queue position),
/// running, complete (with its result) or failed (with the error). A job that failed is still
/// a successful lookup, so it answers 200 with `"status": "failed"`.
///
/// Results are kept for about 24 hours after a job finishes; after that, and for ids the queue
/// never issued, the answer is a 404.
pub async fn job_handler(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<JobStatus>, ApiError> {
    let job_id: JobId = id
        .parse()
        .map_err(|_| ApiError::bad_request(format!("'{id}' is not a valid job id")))?;
    state
        .jobs
        .status(job_id)
        .map(Json)
        .ok_or_else(|| ApiError::not_found(format!("no job {id}; it may have expired")))
}

#[cfg(test)]
mod test {
    use crate::backtest::{BacktestResult, TradingCosts};
    use crate::config::platform::PlatformType;
    use crate::error::GreedError;
    use crate::jobs::{Job, JobOutput};
    use crate::platform::noop::NoOpPlatform;
    use crate::server::{start, AppState};
    use chrono::{TimeZone, Utc};
    use serde_json::Value;
    use std::path::PathBuf;
    use std::sync::Arc;
    use tokio::sync::oneshot;

    fn state() -> Arc<AppState> {
        Arc::new(AppState::new(
            PlatformType::Alpaca,
            false,
            NoOpPlatform::arc(),
            PathBuf::from("unused.duckdb"),
        ))
    }

    fn backtest_job() -> Job {
        Box::new(|_| {
            Box::pin(async {
                let start = Utc.with_ymd_and_hms(2026, 1, 5, 0, 0, 0).unwrap();
                Ok(JobOutput::Backtest(BacktestResult::new(
                    start..start,
                    100.0,
                    110.0,
                    2,
                    0,
                    TradingCosts::default(),
                )))
            })
        })
    }

    async fn get(addr: std::net::SocketAddr, path: &str) -> (reqwest::StatusCode, Value) {
        let response = reqwest::get(format!("http://{addr}{path}")).await.unwrap();
        let status = response.status();
        (
            status,
            serde_json::from_str(&response.text().await.unwrap()).unwrap(),
        )
    }

    async fn settle() {
        for _ in 0..50 {
            tokio::task::yield_now().await;
        }
    }

    #[tokio::test]
    async fn a_completed_job_returns_its_result() {
        let state = state();
        let id = state.jobs.enqueue(backtest_job());
        let addr = start(state).await.unwrap();
        settle().await;

        let (status, body) = get(addr, &format!("/jobs/{id}")).await;

        assert!(status.is_success());
        assert_eq!(body["status"], "complete");
        assert_eq!(body["result"]["type"], "backtest");
        assert_eq!(body["result"]["final_value"], 110.0);
        assert_eq!(body["result"]["trade_count"], 2);
    }

    #[tokio::test]
    async fn pending_jobs_report_their_position_and_running_jobs_report_running() {
        let state = state();
        let (open, wait) = oneshot::channel::<()>();
        let running = state.jobs.enqueue(Box::new(move |_| {
            Box::pin(async move {
                wait.await.ok();
                Err(GreedError::new("stopped"))
            })
        }));
        let pending = state.jobs.enqueue(backtest_job());
        let addr = start(state).await.unwrap();
        settle().await;

        let (_, body) = get(addr, &format!("/jobs/{running}")).await;
        assert_eq!(body["status"], "running");
        let (_, body) = get(addr, &format!("/jobs/{pending}")).await;
        assert_eq!(body["status"], "pending");
        assert_eq!(body["position"], 1);

        open.send(()).unwrap();
        settle().await;
        let (status, body) = get(addr, &format!("/jobs/{running}")).await;
        assert!(status.is_success());
        assert_eq!(body["status"], "failed");
        assert!(body["message"].as_str().unwrap().contains("stopped"));
    }

    #[tokio::test]
    async fn an_unknown_job_is_a_404_with_the_standard_error_body() {
        let addr = start(state()).await.unwrap();

        let (status, body) = get(addr, &format!("/jobs/{}", crate::jobs::JobId::new())).await;

        assert_eq!(status, reqwest::StatusCode::NOT_FOUND);
        assert!(body["message"].is_string());
    }

    #[tokio::test]
    async fn a_malformed_job_id_is_a_400() {
        let addr = start(state()).await.unwrap();

        let (status, body) = get(addr, "/jobs/nope").await;

        assert_eq!(status, reqwest::StatusCode::BAD_REQUEST);
        assert!(body["message"].as_str().unwrap().contains("nope"));
    }
}
