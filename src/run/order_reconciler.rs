use crate::db;
use crate::db::orders::OrderRecord;
use crate::platform::order::slippage::slippage_bps;
use crate::platform::order::Order;
use crate::platform::FinancialPlatform;
use log::{debug, info, warn};
use std::path::PathBuf;
use std::sync::Arc;

/// Brings recorded orders up to date with what the platform reports. Orders are written when they
/// are placed, before they have filled, so this follows them until they finish. When an order that
/// filled at all finishes, it works out the slippage against the reference price saved at
/// submission, logs it, and stores it with the order.
///
/// It only asks the platform about orders when some recorded order is still in flight, so quiet
/// periods cost no requests. Failures are logged and swallowed: it must never stop trading.
pub struct OrderReconciler {
    platform: Arc<dyn FinancialPlatform>,
    db_path: PathBuf,
}

impl OrderReconciler {
    pub fn new(platform: Arc<dyn FinancialPlatform>, db_path: PathBuf) -> Self {
        Self { platform, db_path }
    }

    pub async fn reconcile(&self) {
        // The network call happens between two short DB sessions so the write lock is never held
        // while waiting on the platform.
        let Some(unfinished) = self.unfinished_orders().await else {
            return;
        };
        if unfinished.is_empty() {
            return;
        }
        let platform_orders = match self.platform.recent_orders().await {
            Ok(orders) => orders,
            Err(e) => {
                warn!("failed to fetch orders to reconcile: {e}");
                return;
            }
        };
        let updated: Vec<OrderRecord> = unfinished
            .iter()
            .filter_map(|record| {
                let order = platform_orders
                    .iter()
                    .find(|order| OrderRecord::new(order, None, false).id == record.id)?;
                Some(settle(record, order))
            })
            .collect();
        self.save(&updated).await;
    }

    async fn unfinished_orders(&self) -> Option<Vec<OrderRecord>> {
        let connection = match db::open_for_write_with_retry(&self.db_path).await {
            Ok(connection) => connection,
            Err(e) => {
                warn!("failed to open db to reconcile orders: {e}");
                return None;
            }
        };
        match db::orders::select_unfinished(&connection) {
            Ok(records) => Some(records),
            Err(e) => {
                warn!("failed to read unfinished orders: {e}");
                None
            }
        }
    }

    async fn save(&self, records: &[OrderRecord]) {
        if records.is_empty() {
            return;
        }
        let connection = match db::open_for_write_with_retry(&self.db_path).await {
            Ok(connection) => connection,
            Err(e) => {
                warn!("failed to open db to save reconciled orders: {e}");
                return;
            }
        };
        for record in records {
            if let Err(e) = db::orders::upsert(&connection, record) {
                warn!("failed to save reconciled order {}: {e}", record.id);
                continue;
            }
            log_outcome(record);
        }
    }
}

/// The recorded order refreshed with the platform's latest view of it, with slippage calculated
/// once the order has finished with at least one fill. A partial fill that was then canceled or
/// expired counts, using the average price of what did fill. Placement-time details, such as the
/// reference price, carry over from the recorded order.
fn settle(record: &OrderRecord, order: &Order) -> OrderRecord {
    let mut settled = OrderRecord::new(order, record.reference_price, record.is_simulated);
    let filled = settled.filled_quantity > 0.0;
    if order.status.is_final() && filled {
        settled.slippage_bps = match (record.reference_price, settled.average_fill_price) {
            (Some(reference), Some(fill)) => slippage_bps(order.side, reference, fill),
            _ => None,
        };
    }
    settled
}

fn log_outcome(record: &OrderRecord) {
    match (
        record.slippage_bps,
        record.reference_price,
        record.average_fill_price,
    ) {
        (Some(slippage), Some(reference), Some(fill)) => info!(
            "order {} {} {} finished {}: filled at {:.4} vs reference {:.4}, slippage {:.2} bps",
            record.id, record.side, record.symbol, record.status, fill, reference, slippage
        ),
        _ => debug!(
            "order {} {} {} is now {}, no slippage calculated",
            record.id, record.side, record.symbol, record.status
        ),
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::asset::AssetSymbol;
    use crate::db::bootstrap_at;
    use crate::platform::id::Id;
    use crate::platform::order::side::OrderSide;
    use crate::platform::order::status::Status;
    use crate::platform::MockPlatform;
    use duckdb::Connection;
    use num_decimal::Num;
    use uuid::Uuid;

    fn order(n: u128, side: OrderSide, status: Status) -> Order {
        Order {
            id: Id::Uuid(Uuid::from_u128(n)),
            symbol: AssetSymbol::new("VTI"),
            side,
            status,
            ..Default::default()
        }
    }

    fn filled(order: Order, quantity: i32, price: i32) -> Order {
        Order {
            filled_quantity: Num::from(quantity),
            average_fill_price: Some(Num::from(price)),
            ..order
        }
    }

    fn recorded(order: &Order, reference: Option<f64>) -> OrderRecord {
        OrderRecord::new(order, reference, false)
    }

    fn temp_db_path() -> PathBuf {
        std::env::temp_dir().join(format!("greed_test_{}.duckdb", Uuid::new_v4()))
    }

    fn stored(path: &PathBuf, n: u128) -> OrderRecord {
        let connection = Connection::open(path).expect("db should open");
        db::orders::find(&connection, &Uuid::from_u128(n).to_string())
            .expect("find should work")
            .expect("order should be stored")
    }

    #[test]
    fn settle_calculates_slippage_for_a_filled_buy() {
        let placed = order(1, OrderSide::Buy, Status::Accepted);
        let record = recorded(&placed, Some(100.0));
        let fill = filled(order(1, OrderSide::Buy, Status::Filled), 2, 101);

        let settled = settle(&record, &fill);

        assert_eq!(settled.status, "filled");
        assert_eq!(settled.average_fill_price, Some(101.0));
        assert_eq!(settled.reference_price, Some(100.0));
        assert!((settled.slippage_bps.unwrap() - 100.0).abs() < 1e-9);
    }

    #[test]
    fn settle_calculates_slippage_for_a_filled_sell() {
        let record = recorded(&order(1, OrderSide::Sell, Status::Accepted), Some(100.0));
        let fill = filled(order(1, OrderSide::Sell, Status::Filled), 1, 99);

        let settled = settle(&record, &fill);

        assert!((settled.slippage_bps.unwrap() - 100.0).abs() < 1e-9);
    }

    #[test]
    fn settle_waits_for_the_order_to_finish() {
        let record = recorded(&order(1, OrderSide::Buy, Status::Accepted), Some(100.0));
        let partial = filled(order(1, OrderSide::Buy, Status::PartiallyFilled), 1, 101);

        let settled = settle(&record, &partial);

        assert_eq!(settled.status, "partially_filled");
        assert_eq!(settled.filled_quantity, 1.0);
        assert_eq!(settled.slippage_bps, None);
    }

    #[test]
    fn settle_counts_a_partial_fill_that_was_canceled() {
        let record = recorded(&order(1, OrderSide::Buy, Status::Accepted), Some(100.0));
        let canceled = filled(order(1, OrderSide::Buy, Status::Canceled), 1, 102);

        let settled = settle(&record, &canceled);

        assert!((settled.slippage_bps.unwrap() - 200.0).abs() < 1e-9);
    }

    #[test]
    fn settle_has_no_slippage_for_an_order_that_never_filled() {
        let record = recorded(&order(1, OrderSide::Buy, Status::Accepted), Some(100.0));
        let canceled = order(1, OrderSide::Buy, Status::Canceled);

        let settled = settle(&record, &canceled);

        assert_eq!(settled.status, "canceled");
        assert_eq!(settled.slippage_bps, None);
    }

    #[test]
    fn settle_has_no_slippage_without_a_reference_price() {
        let record = recorded(&order(1, OrderSide::Buy, Status::Accepted), None);
        let fill = filled(order(1, OrderSide::Buy, Status::Filled), 1, 101);

        let settled = settle(&record, &fill);

        assert_eq!(settled.slippage_bps, None);
        assert_eq!(settled.average_fill_price, Some(101.0));
    }

    #[tokio::test]
    async fn reconcile_stores_slippage_when_a_recorded_order_fills() {
        let path = temp_db_path();
        let connection = bootstrap_at(&path).expect("bootstrap should succeed");
        let placed = order(1, OrderSide::Buy, Status::Accepted);
        db::orders::upsert(&connection, &recorded(&placed, Some(100.0))).unwrap();
        drop(connection);
        let fill = filled(order(1, OrderSide::Buy, Status::Filled), 1, 101);
        let platform = MockPlatform::new().with_recent_orders(vec![fill]).arc();

        OrderReconciler::new(platform, path.clone())
            .reconcile()
            .await;

        let stored = stored(&path, 1);
        assert_eq!(stored.status, "filled");
        assert_eq!(stored.reference_price, Some(100.0));
        assert!((stored.slippage_bps.unwrap() - 100.0).abs() < 1e-9);
        std::fs::remove_file(&path).ok();
    }

    #[tokio::test]
    async fn reconcile_leaves_orders_the_platform_does_not_list() {
        let path = temp_db_path();
        let connection = bootstrap_at(&path).expect("bootstrap should succeed");
        let placed = order(1, OrderSide::Buy, Status::Accepted);
        db::orders::upsert(&connection, &recorded(&placed, Some(100.0))).unwrap();
        drop(connection);
        let other = filled(order(2, OrderSide::Buy, Status::Filled), 1, 101);
        let platform = MockPlatform::new().with_recent_orders(vec![other]).arc();

        OrderReconciler::new(platform, path.clone())
            .reconcile()
            .await;

        assert_eq!(stored(&path, 1).status, "accepted");
        std::fs::remove_file(&path).ok();
    }

    #[tokio::test]
    async fn reconcile_does_nothing_when_no_order_is_in_flight() {
        let path = temp_db_path();
        let connection = bootstrap_at(&path).expect("bootstrap should succeed");
        let done = filled(order(1, OrderSide::Buy, Status::Filled), 1, 101);
        let mut record = recorded(&done, Some(100.0));
        record.slippage_bps = Some(100.0);
        db::orders::upsert(&connection, &record).unwrap();
        drop(connection);
        // Reports a different fill price; a finished order must not be revisited.
        let changed = filled(order(1, OrderSide::Buy, Status::Filled), 1, 150);
        let platform = MockPlatform::new().with_recent_orders(vec![changed]).arc();

        OrderReconciler::new(platform, path.clone())
            .reconcile()
            .await;

        let stored = stored(&path, 1);
        assert_eq!(stored.average_fill_price, Some(101.0));
        assert_eq!(stored.slippage_bps, Some(100.0));
        std::fs::remove_file(&path).ok();
    }
}
