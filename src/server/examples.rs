//! Example request and response bodies for the job endpoints.
//!
//! One source for both `greed info server` and `GET /routes`. Requests are JSON literals checked
//! by tests against the real request types and posted to a real server; responses are built by
//! serializing the real response types, so neither can drift from the code.

use crate::backtest::{BacktestResult, TradingCosts};
use crate::jobs::{JobId, JobOutput, JobStatus};
use crate::server::handlers::BacktestLinks;
use crate::server::request::JobLink;
use crate::server::routes::ServerRoute;
use chrono::{TimeZone, Utc};
use serde_json::Value;

/// A complete `POST /backtest` body: the config as JSON plus every option.
pub const BACKTEST_REQUEST: &str = r#"{
  "config": {
    "platform": "alpaca",
    "interval": 60,
    "tactics": [
      {
        "name": "ETF",
        "buy": {
          "for": { "stock": "VTI" },
          "when": { "below_median_percent": 5.0, "median_period": "month" },
          "do": { "buy_percent": 10.0 }
        },
        "sell": {
          "for": { "stock": "VTI" },
          "when": { "gain_above_percent": 5.0 },
          "do": { "sell_all": true }
        }
      }
    ]
  },
  "from": "2026-01-01",
  "to": "2026-06-30",
  "starting_cash": 100000,
  "fee": 1.0,
  "slippage_bps": 5.0,
  "is_simulated": false,
  "no_backfill": false
}"#;

/// A complete `POST /backfill` body: the config as JSON plus every option.
pub const BACKFILL_REQUEST: &str = r#"{
  "config": {
    "platform": "alpaca",
    "interval": 60,
    "tactics": [
      {
        "name": "ETF",
        "buy": {
          "for": { "stock": "VTI" },
          "when": { "below_median_percent": 5.0, "median_period": "month" },
          "do": { "buy_percent": 10.0 }
        },
        "sell": {
          "for": { "stock": "VTI" },
          "when": { "gain_above_percent": 5.0 },
          "do": { "sell_all": true }
        }
      }
    ]
  },
  "months": 3,
  "is_simulated": false,
  "requests_per_minute": 200
}"#;

fn example_id(n: u8) -> JobId {
    format!("00000000-0000-0000-0000-{n:012}")
        .parse()
        .expect("a valid UUID")
}

fn to_value<T: serde::Serialize>(value: T) -> Value {
    serde_json::to_value(value).expect("examples serialize")
}

/// An example request body for `route`, if it takes one.
pub fn request_example(route: ServerRoute) -> Option<Value> {
    let text = match route {
        ServerRoute::Backfill => BACKFILL_REQUEST,
        ServerRoute::Backtest => BACKTEST_REQUEST,
        _ => return None,
    };
    Some(serde_json::from_str(text).expect("example request is valid JSON"))
}

/// The `complete` status of a finished backtest, as `GET /jobs/{id}` returns it.
fn complete_backtest() -> JobStatus {
    let range = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap()
        ..Utc.with_ymd_and_hms(2026, 6, 30, 0, 0, 0).unwrap();
    JobStatus::Complete {
        result: JobOutput::Backtest(BacktestResult::new(
            range,
            100_000.0,
            104_250.0,
            12,
            0,
            TradingCosts {
                fee: 1.0,
                slippage_bps: 5.0,
            },
        )),
    }
}

/// An example response body for `route`, if there is one worth showing.
pub fn response_example(route: ServerRoute) -> Option<Value> {
    match route {
        ServerRoute::Backfill => Some(to_value(JobLink::new(example_id(1)))),
        ServerRoute::Backtest => Some(to_value(BacktestLinks {
            backfill: Some(JobLink::new(example_id(1))),
            backtest: JobLink::new(example_id(2)),
        })),
        ServerRoute::Job => Some(to_value([
            JobStatus::Pending { position: 1 },
            JobStatus::Running {
                phase: Some("Simulating".to_string()),
            },
            complete_backtest(),
            JobStatus::Failed {
                message: "the backfill failed".to_string(),
            },
        ])),
        _ => None,
    }
}

/// `value` as pretty JSON, indented by `indent` spaces, for the info page.
pub fn pretty(value: &Value, indent: usize) -> String {
    let pad = " ".repeat(indent);
    serde_json::to_string_pretty(value)
        .expect("examples serialize")
        .lines()
        .map(|line| format!("{pad}{line}"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::config::platform::PlatformType;
    use crate::config::Config;
    use crate::platform::noop::NoOpPlatform;
    use crate::server::handlers::BackfillBody;
    use crate::server::handlers::BacktestBody;
    use crate::server::start;
    use crate::server::state::AppState;
    use axum::http::StatusCode;
    use std::path::PathBuf;
    use std::sync::Arc;

    #[test]
    fn the_backtest_example_is_a_valid_body() {
        let body: BacktestBody = serde_json::from_str(BACKTEST_REQUEST).unwrap();

        assert_eq!(body.config.tactics.len(), 1);
        assert!(body.time_range.resolve(Utc::now()).is_ok());
        let config: Config = serde_json::from_value(
            serde_json::from_str::<Value>(BACKTEST_REQUEST).unwrap()["config"].clone(),
        )
        .unwrap();
        assert_eq!(config, body.config);
    }

    #[test]
    fn the_backfill_example_is_a_valid_body() {
        let body: BackfillBody = serde_json::from_str(BACKFILL_REQUEST).unwrap();

        assert_eq!(body.config.tactics.len(), 1);
        assert_eq!(body.requests_per_minute, Some(200));
        assert!(body.time_range.resolve(Utc::now()).is_ok());
    }

    #[test]
    fn only_the_job_endpoints_have_examples() {
        for route in ServerRoute::all() {
            let takes_body = matches!(route, ServerRoute::Backfill | ServerRoute::Backtest);
            assert_eq!(request_example(*route).is_some(), takes_body, "{route:?}");
        }
        assert!(response_example(ServerRoute::Job).is_some());
        assert!(response_example(ServerRoute::Ping).is_none());
    }

    #[test]
    fn job_responses_name_a_pollable_path() {
        let link = response_example(ServerRoute::Backfill).unwrap();

        assert_eq!(link["job_id"], example_id(1).to_string());
        assert_eq!(link["status"], format!("/jobs/{}", example_id(1)));
        let statuses = response_example(ServerRoute::Job).unwrap();
        assert_eq!(statuses[2]["status"], "complete");
        assert_eq!(statuses[2]["result"]["type"], "backtest");
    }

    #[tokio::test]
    async fn a_server_accepts_both_documented_bodies() {
        let state = Arc::new(AppState::new(
            PlatformType::Alpaca,
            false,
            NoOpPlatform::arc(),
            PathBuf::from("unused.duckdb"),
        ));
        // Keep the worker busy so the queued jobs never run (and never use the network).
        let (open, wait) = tokio::sync::oneshot::channel::<()>();
        state.jobs.enqueue(Box::new(move |_| {
            Box::pin(async move {
                wait.await.ok();
                Err(crate::error::GreedError::new("released"))
            })
        }));
        let addr = start(state).await.unwrap();

        for (route, body) in [
            ("backfill", BACKFILL_REQUEST),
            ("backtest", BACKTEST_REQUEST),
        ] {
            let response = reqwest::Client::new()
                .post(format!("http://{addr}/{route}"))
                .body(body)
                .send()
                .await
                .unwrap();
            let status = StatusCode::from_u16(response.status().as_u16()).unwrap();
            assert_eq!(
                status,
                StatusCode::ACCEPTED,
                "{route}: {}",
                response.text().await.unwrap()
            );
        }
        drop(open);
    }
}
