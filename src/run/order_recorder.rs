use crate::asset::AssetSymbol;
use crate::db;
use crate::db::orders::OrderRecord;
use crate::error::GreedError;
use crate::platform::account::Account;
use crate::platform::bar::bar_request::BarRequest;
use crate::platform::bars::Bars;
use crate::platform::order::Order;
use crate::platform::position::Position;
use crate::platform::quote::Quote;
use crate::platform::rate_limit::RateLimit;
use crate::platform::request::OrderRequest;
use crate::platform::FinancialPlatform;
use async_trait::async_trait;
use log::{debug, warn};
use std::path::PathBuf;
use std::sync::Arc;

/// A platform that writes down every order placed through it. Everything except `place_order`
/// passes straight through, so wrapping the run's platform records orders from tactics and agent
/// tools alike without touching either.
///
/// Before submitting, it looks up the symbol's quote and stores its mid price as the order's
/// reference price. Alpaca reports no slippage, so this is what a fill is later compared against.
/// Recording must never stop trading: a failed quote lookup or DB write is logged and the order
/// carries on.
pub struct OrderRecordingPlatform {
    inner: Arc<dyn FinancialPlatform>,
    db_path: PathBuf,
    is_simulated: bool,
}

impl OrderRecordingPlatform {
    pub fn new(inner: Arc<dyn FinancialPlatform>, db_path: PathBuf, is_simulated: bool) -> Self {
        Self {
            inner,
            db_path,
            is_simulated,
        }
    }

    async fn reference_price(&self, symbol: &AssetSymbol) -> Option<f64> {
        let quotes = match self.inner.latest_quotes(std::slice::from_ref(symbol)).await {
            Ok(quotes) => quotes,
            Err(e) => {
                warn!("no reference price for {symbol} order, quote lookup failed: {e}");
                return None;
            }
        };
        let price = quotes
            .iter()
            .find(|quote| &quote.symbol == symbol)
            .or(quotes.first())
            .and_then(Quote::mid_price);
        if price.is_none() {
            warn!("no reference price for {symbol} order, quote had no usable bid or ask");
        }
        price
    }

    async fn record(&self, order: &Order, reference_price: Option<f64>) {
        let connection = match db::open_for_write_with_retry(&self.db_path).await {
            Ok(connection) => connection,
            Err(e) => {
                warn!("failed to open db to record order {}: {e}", order.symbol);
                return;
            }
        };
        let record = OrderRecord::new(order, reference_price, self.is_simulated);
        match db::orders::upsert(&connection, &record) {
            Ok(()) => debug!("recorded order {}", record.id),
            Err(e) => warn!("failed to record order {}: {e}", record.id),
        }
    }
}

#[async_trait]
impl FinancialPlatform for OrderRecordingPlatform {
    async fn account(&self) -> Result<Account, GreedError> {
        self.inner.account().await
    }

    async fn bars(&self, bars_request: BarRequest) -> Result<Bars, GreedError> {
        self.inner.bars(bars_request).await
    }

    async fn latest_quotes(&self, symbols: &[AssetSymbol]) -> Result<Vec<Quote>, GreedError> {
        self.inner.latest_quotes(symbols).await
    }

    async fn place_order(&self, order_request: OrderRequest) -> Result<Order, GreedError> {
        let reference_price = self.reference_price(&order_request.symbol).await;
        let order = self.inner.place_order(order_request).await?;
        self.record(&order, reference_price).await;
        Ok(order)
    }

    async fn positions(&self) -> Result<Vec<Position>, GreedError> {
        self.inner.positions().await
    }

    async fn open_orders(&self) -> Result<Vec<Order>, GreedError> {
        self.inner.open_orders().await
    }

    async fn recent_orders(&self) -> Result<Vec<Order>, GreedError> {
        self.inner.recent_orders().await
    }

    fn rate_limit(&self) -> Option<RateLimit> {
        self.inner.rate_limit()
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::db::bootstrap_at;
    use crate::platform::order::side::OrderSide;
    use crate::platform::MockPlatform;
    use duckdb::Connection;
    use uuid::Uuid;

    fn quote(symbol: &str, bid: f64, ask: f64) -> Quote {
        Quote {
            symbol: AssetSymbol::new(symbol),
            bid_price: bid,
            ask_price: ask,
            ..Default::default()
        }
    }

    fn placed_order() -> Order {
        Order {
            symbol: AssetSymbol::new("VTI"),
            side: OrderSide::Buy,
            ..Default::default()
        }
    }

    fn temp_db_path() -> PathBuf {
        std::env::temp_dir().join(format!("greed_test_{}.duckdb", Uuid::new_v4()))
    }

    fn request() -> OrderRequest {
        OrderRequest::market_order_buy(
            AssetSymbol::new("VTI"),
            crate::platform::order::amount::Amount::Quantity(1.0),
        )
    }

    fn recorded(path: &PathBuf) -> Vec<(String, Option<f64>, bool)> {
        let connection = Connection::open(path).expect("db should open");
        let mut statement = connection
            .prepare("SELECT symbol, reference_price, is_simulated FROM orders")
            .expect("query should prepare");
        statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .expect("query should run")
            .map(|row| row.expect("row should read"))
            .collect()
    }

    #[tokio::test]
    async fn place_order_records_the_order_with_the_quote_mid_as_reference_price() {
        let path = temp_db_path();
        bootstrap_at(&path).expect("bootstrap should succeed");
        let mock = MockPlatform::new()
            .with_quotes(vec![quote("VTI", 99.0, 101.0)])
            .with_place_order_result(placed_order())
            .arc();
        let platform = OrderRecordingPlatform::new(mock, path.clone(), true);

        let order = platform.place_order(request()).await.expect("should place");

        assert_eq!(order, placed_order());
        assert_eq!(
            recorded(&path),
            vec![("VTI".to_string(), Some(100.0), true)]
        );
        std::fs::remove_file(&path).ok();
    }

    #[tokio::test]
    async fn place_order_still_records_when_there_is_no_quote() {
        let path = temp_db_path();
        bootstrap_at(&path).expect("bootstrap should succeed");
        let mock = MockPlatform::new()
            .with_place_order_result(placed_order())
            .arc();
        let platform = OrderRecordingPlatform::new(mock, path.clone(), false);

        platform.place_order(request()).await.expect("should place");

        assert_eq!(recorded(&path), vec![("VTI".to_string(), None, false)]);
        std::fs::remove_file(&path).ok();
    }

    #[tokio::test]
    async fn place_order_still_returns_the_order_when_the_db_is_unusable() {
        let path =
            std::env::temp_dir().join(format!("greed_missing_{}/orders.duckdb", Uuid::new_v4()));
        let mock = MockPlatform::new()
            .with_quotes(vec![quote("VTI", 99.0, 101.0)])
            .with_place_order_result(placed_order())
            .arc();
        let platform = OrderRecordingPlatform::new(mock, path, false);

        let order = platform.place_order(request()).await;

        assert_eq!(order.expect("should place"), placed_order());
    }
}
