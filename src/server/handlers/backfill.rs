use crate::backfill::{backfill, BackfillOutcome, BackfillRequest, BackfillTarget};
use crate::config::Config;
use crate::error::GreedError;
use crate::jobs::{Job, JobOutput};
use crate::platform::args::PlatformArgs;
use crate::server::error::ApiError;
use crate::server::request::{config_symbols, parse_json_body, JobLink};
use crate::server::state::AppState;
use crate::time_range::TimeRangeSpec;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::Json;
use chrono::Utc;
use serde::Deserialize;
use std::sync::Arc;

/// Body of `POST /backfill`: the CLI's backfill options, with the config sent inline instead of
/// as a file path.
#[derive(Debug, Deserialize)]
pub struct BackfillBody {
    /// The greed config as JSON, in the same shape as its TOML. Every symbol it trades is
    /// backfilled.
    pub config: Config,
    /// `from`, `to`, `days`, `months` or `years`, exactly as for `greed backfill`. With none
    /// of them the window is the last year.
    #[serde(flatten)]
    pub time_range: TimeRangeSpec,
    /// Fetch with the paper account's credentials instead of the live account's.
    #[serde(default)]
    pub is_simulated: bool,
    /// Requests per minute to pace to; defaults to the platform's free-tier limit.
    pub requests_per_minute: Option<u32>,
}

/// Queues a backfill for every symbol in the posted config and returns a link to poll for the
/// result. The server's own database is used, never a path from the request.
///
/// The CLI's `--dry-run` isn't offered: a dry run is an instant read, not a job to wait on.
pub async fn backfill_handler(
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Result<(StatusCode, Json<JobLink>), ApiError> {
    let body: BackfillBody = parse_json_body(&body)?;
    if body.requests_per_minute == Some(0) {
        return Err(ApiError::bad_request(
            "requests_per_minute must be at least 1",
        ));
    }
    // Fail now, not minutes later inside the job, on a range that can never resolve.
    body.time_range
        .resolve(Utc::now())
        .map_err(|e| ApiError::bad_request(e.to_string()))?;
    let (platform_type, symbols) = config_symbols(&state, &body.config).await?;
    let request = BackfillRequest {
        target: BackfillTarget::Symbols(symbols),
        time_range: body.time_range,
        db_path: Some(state.db_path.clone()),
        platform_type,
        platform_args: PlatformArgs {
            is_simulated: body.is_simulated,
            requests_per_minute: body.requests_per_minute,
        },
        dry_run: false,
    };
    let id = state.jobs.enqueue(backfill_job(request));
    Ok((StatusCode::ACCEPTED, Json(JobLink::new(id))))
}

/// A queue job that runs `request` and reports what it fetched.
pub fn backfill_job(request: BackfillRequest) -> Job {
    Box::new(move |progress| {
        Box::pin(async move {
            match backfill(request, &progress).await? {
                BackfillOutcome::Fetched(report) => Ok(JobOutput::Backfill(report)),
                BackfillOutcome::Planned(_) => {
                    Err(GreedError::new("a queued backfill can't be a dry run"))
                }
            }
        })
    })
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::config::platform::PlatformType;
    use crate::fixture;
    use crate::platform::noop::NoOpPlatform;
    use crate::server::start;
    use serde_json::{json, Value};
    use std::path::PathBuf;
    use tokio::sync::oneshot;

    fn state() -> Arc<AppState> {
        Arc::new(AppState::new(
            PlatformType::Alpaca,
            false,
            NoOpPlatform::arc(),
            PathBuf::from("unused.duckdb"),
        ))
    }

    /// Keeps the queue's worker busy so a queued backfill never actually runs (and never
    /// reaches for the network) while the test inspects it.
    fn block_queue(state: &AppState) -> oneshot::Sender<()> {
        let (open, wait) = oneshot::channel::<()>();
        state.jobs.enqueue(Box::new(move |_| {
            Box::pin(async move {
                wait.await.ok();
                Err(GreedError::new("released"))
            })
        }));
        open
    }

    /// A fixture config as the JSON a client would send.
    fn config_json(file: &str) -> Value {
        let text = std::fs::read_to_string(fixture::path(file)).unwrap();
        toml::from_str::<Value>(&text).unwrap()
    }

    async fn post(addr: std::net::SocketAddr, body: String) -> (StatusCode, Value) {
        let response = reqwest::Client::new()
            .post(format!("http://{addr}/backfill"))
            .body(body)
            .send()
            .await
            .unwrap();
        let status = StatusCode::from_u16(response.status().as_u16()).unwrap();
        (
            status,
            serde_json::from_str(&response.text().await.unwrap()).unwrap(),
        )
    }

    #[tokio::test]
    async fn every_fixture_config_round_trips_through_json() {
        for file in ["config_single_tactic.toml", "config_multi_tactic.toml"] {
            let from_json: Config = serde_json::from_value(config_json(file)).unwrap();
            let from_toml = fixture::config(file).await;
            assert_eq!(from_json, from_toml, "{file}");
        }
    }

    #[tokio::test]
    async fn a_valid_request_queues_a_job_and_returns_its_link() {
        let state = state();
        let _held = block_queue(&state);
        let addr = start(state).await.unwrap();
        let body = json!({"config": config_json("config_single_tactic.toml"), "days": 3});

        let (status, link) = post(addr, body.to_string()).await;

        assert_eq!(status, StatusCode::ACCEPTED);
        let id = link["job_id"].as_str().unwrap();
        assert_eq!(link["status"], format!("/jobs/{id}"));
        let polled = reqwest::get(format!("http://{addr}{}", link["status"].as_str().unwrap()))
            .await
            .unwrap();
        let polled: Value = serde_json::from_str(&polled.text().await.unwrap()).unwrap();
        assert_eq!(polled["status"], "pending");
    }

    #[tokio::test]
    async fn bad_requests_get_the_standard_error_body() {
        let addr = start(state()).await.unwrap();
        let config = config_json("config_single_tactic.toml");
        let cases = [
            "not json".to_string(),
            json!({}).to_string(),
            json!({"config": config, "requests_per_minute": 0}).to_string(),
            json!({"config": config, "days": 3, "from": "2026-01-01"}).to_string(),
            json!({"config": config_json("config_minimal.toml")}).to_string(),
            json!({"config": config_json("config_strategic.toml")}).to_string(),
        ];

        for body in cases {
            let (status, error) = post(addr, body.clone()).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
            assert!(error["message"].is_string(), "{body}");
        }
    }
}
