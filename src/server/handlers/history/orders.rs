use crate::asset::AssetSymbol;
use crate::db;
use crate::db::orders::select_in_range;
use crate::matches_symbol_filter;
use crate::server::error::ApiError;
use crate::server::handlers::history::params::HistoryQueryParams;
use crate::server::state::AppState;
use axum::extract::{Query, State};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::Value;
use std::sync::Arc;

/// `GET /history/orders` -- the orders greed recorded when it placed them (the `orders` table),
/// filtered by time range and optional comma-separated `symbols`. Each record includes its fill
/// and calculated slippage once known. `interval` does not apply and is ignored.
///
/// Reads through `state.db_path` with a per-request read-only open, like the other history
/// endpoints. This is the database's record of greed's orders; `GET /orders` is the broker's own
/// view of recent orders.
pub async fn orders_history_handler(
    State(state): State<Arc<AppState>>,
    Query(params): Query<HistoryQueryParams>,
) -> Result<Response, ApiError> {
    let range = params.range()?;
    let symbols = params.symbols();

    let connection = db::open_read_only_with_retry(&state.db_path).await?;
    let response = match connection {
        // No DB file yet (e.g. `--record-history` was never enabled): no history, not an error.
        None => Json(Vec::<Value>::new()).into_response(),
        Some(connection) => {
            let records: Vec<_> = select_in_range(&connection, range)?
                .into_iter()
                .filter(|record| {
                    matches_symbol_filter(&symbols, &AssetSymbol::from(record.symbol.as_str()))
                })
                .collect();
            Json(records).into_response()
        }
    };

    Ok(response)
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::config::platform::PlatformType;
    use crate::db::orders::{upsert, OrderRecord};
    use crate::platform::noop::NoOpPlatform;
    use crate::platform::order::Order;
    use chrono::{Duration, Utc};
    use std::path::PathBuf;
    use uuid::Uuid;

    fn temp_db_path() -> PathBuf {
        std::env::temp_dir().join(format!(
            "greed_orders_history_test_{}.duckdb",
            Uuid::new_v4()
        ))
    }

    /// Stores an order for `symbol` submitted a minute ago, so it falls in the default range.
    fn store_order(path: &std::path::Path, symbol: &str) {
        let connection = db::bootstrap_at(path).expect("bootstrap should succeed");
        let order = Order {
            id: crate::platform::id::Id::Uuid(Uuid::new_v4()),
            symbol: AssetSymbol::new(symbol),
            created_at: Utc::now() - Duration::minutes(1),
            submitted_at: Some(Utc::now() - Duration::minutes(1)),
            ..Default::default()
        };
        let mut record = OrderRecord::new(&order, Some(100.0), false);
        record.slippage_bps = Some(12.5);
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

    async fn body_json(response: Response) -> Value {
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    #[tokio::test]
    async fn missing_db_returns_empty_array() {
        let state = state_for(temp_db_path());

        let response = orders_history_handler(State(state), Query(HistoryQueryParams::default()))
            .await
            .expect("handler should succeed");

        assert_eq!(body_json(response).await, serde_json::json!([]));
    }

    #[tokio::test]
    async fn returns_recorded_orders_within_range() {
        let path = temp_db_path();
        store_order(&path, "VTI");

        let response = orders_history_handler(
            State(state_for(path.clone())),
            Query(HistoryQueryParams::default()),
        )
        .await
        .expect("handler should succeed");

        let body = body_json(response).await;
        assert_eq!(body.as_array().expect("should be an array").len(), 1);
        assert_eq!(body[0]["symbol"], "VTI");
        assert_eq!(body[0]["reference_price"], 100.0);
        assert_eq!(body[0]["slippage_bps"], 12.5);

        std::fs::remove_file(&path).ok();
    }

    #[tokio::test]
    async fn filters_by_symbols() {
        let path = temp_db_path();
        for symbol in ["VTI", "AAPL"] {
            store_order(&path, symbol);
        }

        let params = HistoryQueryParams {
            symbols: Some("aapl".to_string()),
            ..Default::default()
        };
        let response = orders_history_handler(State(state_for(path.clone())), Query(params))
            .await
            .expect("handler should succeed");

        let body = body_json(response).await;
        assert_eq!(body.as_array().expect("should be an array").len(), 1);
        assert_eq!(body[0]["symbol"], "AAPL");

        std::fs::remove_file(&path).ok();
    }

    #[tokio::test]
    async fn bad_range_returns_400() {
        let params = HistoryQueryParams {
            from: Some("not-a-date".to_string()),
            ..Default::default()
        };
        let error = orders_history_handler(State(state_for(temp_db_path())), Query(params))
            .await
            .expect_err("handler should fail");

        assert_eq!(
            error.into_response().status(),
            axum::http::StatusCode::BAD_REQUEST
        );
    }
}
