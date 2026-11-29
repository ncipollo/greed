use crate::asset::AssetSymbol;
use crate::db;
use crate::db::orders::select_in_range;
use crate::matches_symbol_filter;
use crate::server::error::ApiError;
use crate::server::handlers::history::params::HistoryQueryParams;
use crate::server::state::AppState;
use crate::slippage_report::SlippageReport;
use axum::extract::{Query, State};
use axum::Json;
use std::sync::Arc;

/// `GET /history/slippage` -- mean and median slippage (in basis points) of the recorded orders,
/// overall and per symbol, filtered by time range and optional comma-separated `symbols`.
/// `interval` does not apply and is ignored.
///
/// Unlike the other history endpoints this returns one JSON object, not an array. A missing
/// database or an empty range gives the empty report (`overall` null, no symbols), not an error.
pub async fn slippage_history_handler(
    State(state): State<Arc<AppState>>,
    Query(params): Query<HistoryQueryParams>,
) -> Result<Json<SlippageReport>, ApiError> {
    let range = params.range()?;
    let symbols = params.symbols();

    let records: Vec<_> = match db::open_read_only_with_retry(&state.db_path).await? {
        Some(connection) => select_in_range(&connection, range)?
            .into_iter()
            .filter(|record| {
                matches_symbol_filter(&symbols, &AssetSymbol::from(record.symbol.as_str()))
            })
            .collect(),
        None => Vec::new(),
    };
    Ok(Json(SlippageReport::from_records(&records)))
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::config::platform::PlatformType;
    use crate::db::orders::{upsert, OrderRecord};
    use crate::platform::noop::NoOpPlatform;
    use crate::platform::order::Order;
    use axum::response::IntoResponse;
    use chrono::{Duration, Utc};
    use serde_json::json;
    use std::path::PathBuf;
    use uuid::Uuid;

    fn temp_db_path() -> PathBuf {
        std::env::temp_dir().join(format!(
            "greed_slippage_history_test_{}.duckdb",
            Uuid::new_v4()
        ))
    }

    fn store_order(path: &std::path::Path, symbol: &str, slippage: Option<f64>) {
        let connection = db::bootstrap_at(path).expect("bootstrap should succeed");
        let order = Order {
            id: crate::platform::id::Id::Uuid(Uuid::new_v4()),
            symbol: AssetSymbol::new(symbol),
            created_at: Utc::now() - Duration::minutes(1),
            submitted_at: Some(Utc::now() - Duration::minutes(1)),
            ..Default::default()
        };
        let record = OrderRecord {
            slippage_bps: slippage,
            ..OrderRecord::new(&order, Some(100.0), false)
        };
        upsert(&connection, &record).expect("upsert should succeed");
    }

    fn state_for(db_path: PathBuf) -> Arc<AppState> {
        Arc::new(AppState::new(
            PlatformType::Alpaca,
            true,
            NoOpPlatform::arc(),
            db_path,
        ))
    }

    #[tokio::test]
    async fn missing_db_returns_the_empty_report() {
        let state = state_for(temp_db_path());

        let Json(report) =
            slippage_history_handler(State(state), Query(HistoryQueryParams::default()))
                .await
                .expect("handler should succeed");

        assert_eq!(report, SlippageReport::default());
    }

    #[tokio::test]
    async fn summarizes_recorded_orders() {
        let path = temp_db_path();
        store_order(&path, "VTI", Some(2.0));
        store_order(&path, "VTI", Some(4.0));
        store_order(&path, "AAPL", Some(-1.0));
        store_order(&path, "AAPL", None);

        let Json(report) = slippage_history_handler(
            State(state_for(path.clone())),
            Query(HistoryQueryParams::default()),
        )
        .await
        .expect("handler should succeed");

        let body = serde_json::to_value(&report).unwrap();
        assert_eq!(body["overall"]["orders"], 3);
        assert_eq!(body["excluded_orders"], 1);
        assert_eq!(
            body["by_symbol"][1],
            json!({"symbol": "VTI", "orders": 2, "mean_bps": 3.0, "median_bps": 3.0})
        );
        std::fs::remove_file(&path).ok();
    }

    #[tokio::test]
    async fn filters_by_symbols() {
        let path = temp_db_path();
        store_order(&path, "VTI", Some(2.0));
        store_order(&path, "AAPL", Some(10.0));
        let params = HistoryQueryParams {
            symbols: Some("aapl".to_string()),
            ..Default::default()
        };

        let Json(report) = slippage_history_handler(State(state_for(path.clone())), Query(params))
            .await
            .expect("handler should succeed");

        assert_eq!(report.by_symbol.len(), 1);
        assert_eq!(report.by_symbol[0].symbol, "AAPL");
        assert_eq!(report.overall.expect("overall").mean_bps, 10.0);
        std::fs::remove_file(&path).ok();
    }

    #[tokio::test]
    async fn bad_range_returns_400() {
        let params = HistoryQueryParams {
            from: Some("not-a-date".to_string()),
            ..Default::default()
        };

        let error = slippage_history_handler(State(state_for(temp_db_path())), Query(params))
            .await
            .expect_err("handler should fail");

        assert_eq!(
            error.into_response().status(),
            axum::http::StatusCode::BAD_REQUEST
        );
    }
}
