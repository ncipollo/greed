use crate::backtest::{
    backfill_for_backtest, run_with_config, BacktestOptions, TradingCosts, DEFAULT_STARTING_CASH,
};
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
use serde::{Deserialize, Serialize};
use std::sync::Arc;

fn default_starting_cash() -> f64 {
    DEFAULT_STARTING_CASH
}

/// Body of `POST /backtest`: the CLI's backtest options, with the config sent inline instead of
/// as a file path. There is no `trace` option; the job result is the summary only.
#[derive(Debug, Deserialize)]
pub struct BacktestBody {
    /// The greed config as JSON, in the same shape as its TOML.
    pub config: Config,
    /// `from`, `to`, `days`, `months` or `years`, exactly as for `greed backtest`. With none
    /// of them the window is the last year.
    #[serde(flatten)]
    pub time_range: TimeRangeSpec,
    #[serde(default = "default_starting_cash")]
    pub starting_cash: f64,
    /// A flat dollar fee on every simulated fill.
    #[serde(default)]
    pub fee: f64,
    /// How far every fill moves against you, in basis points.
    #[serde(default)]
    pub slippage_bps: f64,
    /// Fetch missing bars with the paper account's credentials instead of the live account's.
    #[serde(default)]
    pub is_simulated: bool,
    /// Skip the backfill step and simulate over the bars already stored.
    #[serde(default)]
    pub no_backfill: bool,
}

/// Links to the jobs a backtest request queued.
#[derive(Debug, PartialEq, Serialize)]
pub struct BacktestLinks {
    /// The backfill step, or `null` when `no_backfill` was set.
    pub backfill: Option<JobLink>,
    pub backtest: JobLink,
}

/// Queues a backfill followed by a backtest as one unit, so nothing can run between them, and
/// returns a link to each. If the backfill fails, the backtest is skipped, as the CLI would
/// stop. With `no_backfill`, only the backtest is queued.
///
/// A range such as `days: 30` is pinned to explicit times now, so both steps cover exactly the
/// same window however long they wait in the queue.
pub async fn backtest_handler(
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Result<(StatusCode, Json<BacktestLinks>), ApiError> {
    let body: BacktestBody = parse_json_body(&body)?;
    if body.config.interval == 0 {
        return Err(ApiError::bad_request(
            "the config's interval must be at least 1 second",
        ));
    }
    let range = body
        .time_range
        .resolve(Utc::now())
        .map_err(|e| ApiError::bad_request(e.to_string()))?;
    let (platform_type, symbols) = config_symbols(&state, &body.config).await?;
    let pinned = || pinned_range(&range);
    let options = BacktestOptions {
        config_path: state.config_path.clone().unwrap_or_default(),
        time_range: pinned(),
        starting_cash: body.starting_cash,
        costs: TradingCosts {
            fee: body.fee,
            slippage_bps: body.slippage_bps,
        },
        is_simulated: body.is_simulated,
        db_path: Some(state.db_path.clone()),
        trace: None,
        no_backfill: true,
    };
    options
        .validate()
        .map_err(|e| ApiError::bad_request(e.to_string()))?;

    let backtest = backtest_job(body.config, options);
    let links = if body.no_backfill {
        BacktestLinks {
            backfill: None,
            backtest: JobLink::new(state.jobs.enqueue(backtest)),
        }
    } else {
        let backfill = backfill_step(
            state.db_path.clone(),
            symbols,
            pinned(),
            platform_type,
            PlatformArgs {
                is_simulated: body.is_simulated,
                requests_per_minute: None,
            },
        );
        let ids = state.jobs.enqueue_chain(vec![backfill, backtest]);
        BacktestLinks {
            backfill: Some(JobLink::new(ids[0])),
            backtest: JobLink::new(ids[1]),
        }
    };
    Ok((StatusCode::ACCEPTED, Json(links)))
}

/// `range` as explicit timestamps, to the second.
fn pinned_range(range: &std::ops::Range<chrono::DateTime<Utc>>) -> TimeRangeSpec {
    let format = "%Y-%m-%dT%H:%M:%S";
    TimeRangeSpec {
        from: Some(range.start.format(format).to_string()),
        to: Some(range.end.format(format).to_string()),
        ..Default::default()
    }
}

fn backfill_step(
    db_path: std::path::PathBuf,
    symbols: Vec<crate::asset::AssetSymbol>,
    time_range: TimeRangeSpec,
    platform_type: crate::config::platform::PlatformType,
    platform_args: PlatformArgs,
) -> Job {
    Box::new(move |progress| {
        Box::pin(async move {
            let report = backfill_for_backtest(
                &db_path,
                &symbols,
                &time_range,
                &platform_type,
                platform_args,
                &progress,
            )
            .await?;
            Ok(JobOutput::Backfill(report))
        })
    })
}

/// The simulation is CPU-bound and its strategy runners aren't `Send`, so it runs on a blocking
/// thread with a runtime of its own instead of on the queue's worker.
fn backtest_job(config: Config, options: BacktestOptions) -> Job {
    Box::new(move |progress| {
        Box::pin(async move {
            let result = tokio::task::spawn_blocking(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|e| GreedError::new(&e.to_string()))?;
                runtime.block_on(run_with_config(config, options, &progress))
            })
            .await
            .map_err(|e| GreedError::new(&format!("the backtest task failed: {e}")))??;
            Ok(JobOutput::Backtest(result))
        })
    })
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::config::platform::PlatformType;
    use crate::fixture;
    use crate::jobs::JobStatus;
    use crate::platform::noop::NoOpPlatform;
    use crate::server::start;
    use chrono::TimeZone;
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

    /// Keeps the queue's worker busy so queued jobs never actually run (and never reach for the
    /// network) while the test inspects them.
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

    fn config_json(file: &str) -> Value {
        let text = std::fs::read_to_string(fixture::path(file)).unwrap();
        toml::from_str::<Value>(&text).unwrap()
    }

    async fn post(addr: std::net::SocketAddr, body: String) -> (StatusCode, Value) {
        let response = reqwest::Client::new()
            .post(format!("http://{addr}/backtest"))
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

    #[test]
    fn a_relative_range_is_pinned_to_explicit_times() {
        let start = Utc.with_ymd_and_hms(2026, 1, 5, 14, 30, 0).unwrap();
        let end = Utc.with_ymd_and_hms(2026, 3, 5, 9, 5, 7).unwrap();

        let spec = pinned_range(&(start..end));

        assert_eq!(spec.resolve(end).unwrap(), start..end);
    }

    #[tokio::test]
    async fn queues_a_backfill_then_a_backtest_in_that_order() {
        let state = state();
        let _held = block_queue(&state);
        let addr = start(state.clone()).await.unwrap();
        let body = json!({"config": config_json("config_single_tactic.toml"), "days": 3});

        let (status, links) = post(addr, body.to_string()).await;

        assert_eq!(status, StatusCode::ACCEPTED);
        let backfill = links["backfill"]["job_id"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        let backtest = links["backtest"]["job_id"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(
            links["backtest"]["status"],
            format!("/jobs/{}", links["backtest"]["job_id"].as_str().unwrap())
        );
        // Behind the blocker, back to back: positions 1 and 2.
        assert_eq!(
            state.jobs.status(backfill),
            Some(JobStatus::Pending { position: 1 })
        );
        assert_eq!(
            state.jobs.status(backtest),
            Some(JobStatus::Pending { position: 2 })
        );
    }

    #[tokio::test]
    async fn no_backfill_queues_only_the_backtest() {
        let state = state();
        let _held = block_queue(&state);
        let addr = start(state.clone()).await.unwrap();
        let body = json!({
            "config": config_json("config_single_tactic.toml"),
            "no_backfill": true,
            "starting_cash": 5000,
            "fee": 1.5,
        });

        let (status, links) = post(addr, body.to_string()).await;

        assert_eq!(status, StatusCode::ACCEPTED);
        assert!(links["backfill"].is_null());
        let backtest = links["backtest"]["job_id"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(
            state.jobs.status(backtest),
            Some(JobStatus::Pending { position: 1 })
        );
    }

    #[tokio::test]
    async fn a_backtest_over_stored_bars_runs_end_to_end_through_the_queue() {
        use crate::asset::AssetSymbol;
        use crate::db::{self, stock_bars};
        use crate::platform::bar::time_frame::TimeFrame;
        use crate::platform::bar::Bar;
        use chrono::Duration;

        let db_path =
            std::env::temp_dir().join(format!("greed_server_bt_{}.duckdb", uuid::Uuid::new_v4()));
        db::bootstrap_at(&db_path).unwrap();
        let first = Utc.with_ymd_and_hms(2026, 1, 5, 14, 30, 0).unwrap();
        let switch = Utc.with_ymd_and_hms(2026, 1, 5, 15, 0, 0).unwrap();
        let bars: Vec<Bar> = (0..=60)
            .map(|minute| {
                let timestamp = first + Duration::minutes(minute);
                let price = if timestamp < switch { 100.0 } else { 110.0 };
                Bar {
                    timestamp,
                    open: price,
                    high: price,
                    low: price,
                    close: price,
                    volume: 1,
                }
            })
            .collect();
        let mut connection = db::open_for_write(&db_path).unwrap();
        stock_bars::insert_chunk(
            &mut connection,
            &AssetSymbol::new("VTI"),
            &TimeFrame::OneMinute,
            &((first - Duration::days(35))..(first + Duration::hours(2))),
            &bars,
        )
        .unwrap();
        drop(connection);
        let state = Arc::new(AppState::new(
            PlatformType::Alpaca,
            false,
            NoOpPlatform::arc(),
            db_path.clone(),
        ));
        let addr = start(state).await.unwrap();
        let config = json!({
            "interval": 60,
            "platform": "alpaca",
            "tactics": [{
                "name": "always",
                "buy": {
                    "for": {"stock": "$VTI"},
                    "when": {"always": true},
                    "do": {"buy_percent": 10}
                },
                "sell": {
                    "for": {"stock": "$VTI"},
                    "when": {"never": true},
                    "do": {"sell_all": true}
                }
            }]
        });
        let body = json!({
            "config": config,
            "from": "2026-01-05 14:30",
            "to": "2026-01-05 15:30",
            "no_backfill": true,
        });

        let (status, links) = post(addr, body.to_string()).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{links}");
        let url = format!(
            "http://{addr}{}",
            links["backtest"]["status"].as_str().unwrap()
        );
        let mut polled = Value::Null;
        for _ in 0..200 {
            let response = reqwest::get(&url).await.unwrap();
            polled = serde_json::from_str(&response.text().await.unwrap()).unwrap();
            if polled["status"] == "complete" || polled["status"] == "failed" {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }

        assert_eq!(polled["status"], "complete", "{polled}");
        assert_eq!(polled["result"]["type"], "backtest");
        assert!(polled["result"]["trade_count"].as_u64().unwrap() >= 1);
        assert!(polled["result"]["final_value"].as_f64().unwrap() > 100_000.0);
        std::fs::remove_file(&db_path).ok();
    }
    #[tokio::test]
    async fn bad_requests_get_the_standard_error_body() {
        let addr = start(state()).await.unwrap();
        let config = config_json("config_single_tactic.toml");
        let cases = [
            "not json".to_string(),
            json!({}).to_string(),
            json!({"config": config, "starting_cash": -5}).to_string(),
            json!({"config": config, "fee": -1}).to_string(),
            json!({"config": config, "slippage_bps": -1}).to_string(),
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
