use crate::date::NaiveDateTimeConvert;
use crate::error::GreedError;
use crate::platform::order::amount::Amount;
use crate::platform::order::Order;
use chrono::{DateTime, NaiveDateTime, Utc};
use duckdb::{params, Connection, OptionalExt};
use serde::Serialize;
use std::ops::Range;

/// An order as stored in the `orders` table. Enum-like fields are stored as the same snake_case
/// strings the HTTP API serializes, so records read back the way they were reported.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct OrderRecord {
    pub id: String,
    pub symbol: String,
    pub asset_class: String,
    pub side: String,
    pub order_type: String,
    pub time_in_force: String,
    pub status: String,
    pub quantity: Option<f64>,
    pub notional: Option<f64>,
    pub filled_quantity: f64,
    pub limit_price: Option<f64>,
    pub stop_price: Option<f64>,
    pub created_at: DateTime<Utc>,
    pub submitted_at: Option<DateTime<Utc>>,
    pub filled_at: Option<DateTime<Utc>>,
    /// The market price greed observed when it submitted the order.
    pub reference_price: Option<f64>,
    pub average_fill_price: Option<f64>,
    /// Slippage in basis points versus `reference_price`; positive means a worse fill.
    pub slippage_bps: Option<f64>,
    pub is_simulated: bool,
}

impl OrderRecord {
    pub fn new(order: &Order, reference_price: Option<f64>, is_simulated: bool) -> Self {
        let (quantity, notional) = match order.amount {
            Amount::Quantity(value) => (Some(value), None),
            Amount::Notional(value) => (None, Some(value)),
        };
        Self {
            id: serialized_name(&order.id),
            symbol: order.symbol.to_string(),
            asset_class: serialized_name(&order.asset_class),
            side: serialized_name(&order.side),
            order_type: serialized_name(&order.order_type),
            time_in_force: serialized_name(&order.time_in_force),
            status: serialized_name(&order.status),
            quantity,
            notional,
            filled_quantity: order.filled_quantity.to_f64().unwrap_or(0.0),
            limit_price: order.limit_price.as_ref().and_then(|p| p.to_f64()),
            stop_price: order.stop_price.as_ref().and_then(|p| p.to_f64()),
            created_at: order.created_at,
            submitted_at: order.submitted_at,
            filled_at: order.filled_at,
            reference_price,
            average_fill_price: order.average_fill_price.as_ref().and_then(|p| p.to_f64()),
            slippage_bps: None,
            is_simulated,
        }
    }

    /// The cells for one row of the `greed history orders` table, in column order. Prices and
    /// slippage show `-` when they are not known, e.g. before an order fills.
    pub fn table_row(&self) -> [String; 10] {
        let amount = match (self.quantity, self.notional) {
            (Some(quantity), _) => format!("{quantity:.2} units"),
            (None, Some(notional)) => format!("${notional:.2}"),
            (None, None) => "-".to_string(),
        };
        let submitted = self
            .submitted_at
            .unwrap_or(self.created_at)
            .with_timezone(&chrono::Local)
            .format("%Y-%m-%d %H:%M")
            .to_string();
        let price = |value: Option<f64>| value.map_or("-".to_string(), |v| format!("{v:.2}"));
        [
            submitted,
            self.symbol.clone(),
            self.side.clone(),
            self.order_type.clone(),
            amount,
            self.status.clone(),
            format!("{:.2}", self.filled_quantity),
            price(self.reference_price),
            price(self.average_fill_price),
            price(self.slippage_bps),
        ]
    }
}

fn serialized_name<T: Serialize>(value: &T) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|json| json.as_str().map(str::to_string))
        .unwrap_or_default()
}

/// Inserts the order, or refreshes the fields that change as it progresses (status, fills,
/// slippage). Fields captured at placement, such as `reference_price`, are kept as first
/// written, and a null `slippage_bps` never erases one already calculated.
pub fn upsert(connection: &Connection, record: &OrderRecord) -> Result<(), GreedError> {
    connection.execute(
        "INSERT INTO orders (
            id, symbol, asset_class, side, order_type, time_in_force, status,
            quantity, notional, filled_quantity, limit_price, stop_price,
            created_at, submitted_at, filled_at,
            reference_price, average_fill_price, slippage_bps, is_simulated
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)
        ON CONFLICT (id) DO UPDATE SET
            status = excluded.status,
            filled_quantity = excluded.filled_quantity,
            submitted_at = excluded.submitted_at,
            filled_at = excluded.filled_at,
            average_fill_price = excluded.average_fill_price,
            slippage_bps = COALESCE(excluded.slippage_bps, orders.slippage_bps)",
        params![
            record.id,
            record.symbol,
            record.asset_class,
            record.side,
            record.order_type,
            record.time_in_force,
            record.status,
            record.quantity,
            record.notional,
            record.filled_quantity,
            record.limit_price,
            record.stop_price,
            record.created_at.naive_utc(),
            record.submitted_at.map(|t| t.naive_utc()),
            record.filled_at.map(|t| t.naive_utc()),
            record.reference_price,
            record.average_fill_price,
            record.slippage_bps,
            record.is_simulated,
        ],
    )?;
    Ok(())
}

const COLUMNS: &str = "id, symbol, asset_class, side, order_type, time_in_force, status,
    quantity, notional, filled_quantity, limit_price, stop_price,
    created_at, submitted_at, filled_at,
    reference_price, average_fill_price, slippage_bps, is_simulated";

fn from_row(row: &duckdb::Row<'_>) -> duckdb::Result<OrderRecord> {
    Ok(OrderRecord {
        id: row.get(0)?,
        symbol: row.get(1)?,
        asset_class: row.get(2)?,
        side: row.get(3)?,
        order_type: row.get(4)?,
        time_in_force: row.get(5)?,
        status: row.get(6)?,
        quantity: row.get(7)?,
        notional: row.get(8)?,
        filled_quantity: row.get(9)?,
        limit_price: row.get(10)?,
        stop_price: row.get(11)?,
        created_at: row.get::<_, NaiveDateTime>(12)?.to_utc(),
        submitted_at: row.get::<_, Option<NaiveDateTime>>(13)?.map(|t| t.to_utc()),
        filled_at: row.get::<_, Option<NaiveDateTime>>(14)?.map(|t| t.to_utc()),
        reference_price: row.get(15)?,
        average_fill_price: row.get(16)?,
        slippage_bps: row.get(17)?,
        is_simulated: row.get(18)?,
    })
}

// Only tests look up a single order for now.
#[allow(dead_code)]
pub fn find(connection: &Connection, id: &str) -> Result<Option<OrderRecord>, GreedError> {
    let record = connection
        .query_row(
            &format!("SELECT {COLUMNS} FROM orders WHERE id = ?1"),
            params![id],
            from_row,
        )
        .optional()?;
    Ok(record)
}

/// Orders that have not reached an end state yet (see `Status::is_final`), oldest first, so a
/// reconciliation pass knows which ones to ask the platform about.
pub fn select_unfinished(connection: &Connection) -> Result<Vec<OrderRecord>, GreedError> {
    let mut statement = connection.prepare(&format!(
        "SELECT {COLUMNS} FROM orders
         WHERE status NOT IN ('filled', 'canceled', 'expired', 'rejected')
         ORDER BY created_at ASC"
    ))?;
    let records = statement
        .query_map([], from_row)?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(records)
}

/// Orders submitted within `range` (falling back to when they were created for any with no
/// submission time), oldest first.
pub fn select_in_range(
    connection: &Connection,
    range: Range<DateTime<Utc>>,
) -> Result<Vec<OrderRecord>, GreedError> {
    let mut statement = connection.prepare(&format!(
        "SELECT {COLUMNS} FROM orders
         WHERE COALESCE(submitted_at, created_at) >= ?1 AND COALESCE(submitted_at, created_at) <= ?2
         ORDER BY COALESCE(submitted_at, created_at) ASC, created_at ASC"
    ))?;
    let records = statement
        .query_map(
            params![range.start.naive_utc(), range.end.naive_utc()],
            from_row,
        )?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(records)
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::asset::AssetSymbol;
    use crate::db::migrations::apply;
    use crate::platform::order::side::OrderSide;
    use crate::platform::order::status::Status;
    use chrono::TimeZone;
    use num_decimal::Num;

    fn connection() -> Connection {
        let connection = Connection::open_in_memory().expect("in-memory connection");
        apply(&connection).expect("apply should succeed");
        connection
    }

    fn order() -> Order {
        Order {
            symbol: AssetSymbol::new("VTI"),
            side: OrderSide::Sell,
            amount: Amount::Quantity(2.0),
            status: Status::New,
            created_at: Utc.with_ymd_and_hms(2026, 5, 4, 14, 30, 0).unwrap(),
            submitted_at: Some(Utc.with_ymd_and_hms(2026, 5, 4, 14, 30, 1).unwrap()),
            ..Default::default()
        }
    }

    #[test]
    fn new_maps_quantity_orders() {
        let record = OrderRecord::new(&order(), Some(100.0), true);

        assert_eq!(record.symbol, "VTI");
        assert_eq!(record.side, "sell");
        assert_eq!(record.order_type, "market");
        assert_eq!(record.time_in_force, "day");
        assert_eq!(record.status, "new");
        assert_eq!(record.asset_class, "unknown");
        assert_eq!(record.quantity, Some(2.0));
        assert_eq!(record.notional, None);
        assert_eq!(record.reference_price, Some(100.0));
        assert_eq!(record.slippage_bps, None);
        assert!(record.is_simulated);
    }

    #[test]
    fn table_row_shows_dashes_for_unknown_values() {
        let record = OrderRecord::new(&order(), None, false);

        let row = record.table_row();

        assert_eq!(row[1], "VTI");
        assert_eq!(row[2], "sell");
        assert_eq!(row[3], "market");
        assert_eq!(row[4], "2.00 units");
        assert_eq!(row[5], "new");
        assert_eq!(row[6], "0.00");
        assert_eq!(&row[7..], ["-", "-", "-"]);
    }

    #[test]
    fn table_row_shows_notional_amounts_and_fill_details() {
        let mut record = OrderRecord::new(
            &Order {
                amount: Amount::Notional(50.0),
                ..order()
            },
            Some(100.0),
            false,
        );
        record.average_fill_price = Some(100.1);
        record.slippage_bps = Some(10.0);

        let row = record.table_row();

        assert_eq!(row[4], "$50.00");
        assert_eq!(&row[7..], ["100.00", "100.10", "10.00"]);
    }

    #[test]
    fn new_maps_notional_orders() {
        let order = Order {
            amount: Amount::Notional(50.0),
            ..order()
        };

        let record = OrderRecord::new(&order, None, false);

        assert_eq!(record.quantity, None);
        assert_eq!(record.notional, Some(50.0));
        assert_eq!(record.reference_price, None);
        assert!(!record.is_simulated);
    }

    #[test]
    fn upsert_then_find_round_trips() {
        let connection = connection();
        let mut record = OrderRecord::new(&order(), Some(100.0), false);
        record.limit_price = Some(99.5);

        upsert(&connection, &record).expect("upsert should succeed");
        let found = find(&connection, &record.id).expect("find should succeed");

        assert_eq!(found, Some(record));
    }

    #[test]
    fn find_returns_none_for_unknown_id() {
        let connection = connection();

        let found = find(&connection, "missing").expect("find should succeed");

        assert_eq!(found, None);
    }

    #[test]
    fn upsert_updates_progress_but_keeps_reference_price() {
        let connection = connection();
        let placed = OrderRecord::new(&order(), Some(100.0), false);
        upsert(&connection, &placed).expect("first upsert");
        let filled_order = Order {
            status: Status::Filled,
            filled_quantity: Num::from(2),
            average_fill_price: Some(Num::from(101)),
            filled_at: Some(Utc.with_ymd_and_hms(2026, 5, 4, 14, 30, 5).unwrap()),
            ..order()
        };
        let filled = OrderRecord::new(&filled_order, None, false);

        upsert(&connection, &filled).expect("second upsert");
        let found = find(&connection, &placed.id).unwrap().unwrap();

        assert_eq!(found.status, "filled");
        assert_eq!(found.filled_quantity, 2.0);
        assert_eq!(found.average_fill_price, Some(101.0));
        assert_eq!(found.filled_at, filled_order.filled_at);
        assert_eq!(found.reference_price, Some(100.0));
    }

    #[test]
    fn select_in_range_returns_orders_submitted_in_range_oldest_first() {
        let connection = connection();
        let insert = |n: u128, hour: u32| {
            let order = Order {
                id: crate::platform::id::Id::Uuid(uuid::Uuid::from_u128(n)),
                submitted_at: Some(Utc.with_ymd_and_hms(2026, 5, 4, hour, 0, 0).unwrap()),
                ..order()
            };
            upsert(&connection, &OrderRecord::new(&order, None, false)).unwrap();
        };
        insert(1, 15);
        insert(2, 10);
        insert(3, 12);
        let range = Utc.with_ymd_and_hms(2026, 5, 4, 11, 0, 0).unwrap()
            ..Utc.with_ymd_and_hms(2026, 5, 4, 16, 0, 0).unwrap();

        let records = select_in_range(&connection, range).unwrap();

        let ids: Vec<_> = records.iter().map(|r| r.id.clone()).collect();
        assert_eq!(
            ids,
            vec![
                uuid::Uuid::from_u128(3).to_string(),
                uuid::Uuid::from_u128(1).to_string()
            ]
        );
    }

    #[test]
    fn select_in_range_falls_back_to_created_at_without_a_submission_time() {
        let connection = connection();
        let unsubmitted = Order {
            submitted_at: None,
            ..order()
        };
        upsert(&connection, &OrderRecord::new(&unsubmitted, None, false)).unwrap();
        let range = Utc.with_ymd_and_hms(2026, 5, 4, 14, 0, 0).unwrap()
            ..Utc.with_ymd_and_hms(2026, 5, 4, 15, 0, 0).unwrap();

        let records = select_in_range(&connection, range).unwrap();

        assert_eq!(records.len(), 1);
    }

    #[test]
    fn select_unfinished_returns_only_orders_still_in_flight_oldest_first() {
        let connection = connection();
        let insert = |n: u128, status: Status, hour: u32| {
            let order = Order {
                id: crate::platform::id::Id::Uuid(uuid::Uuid::from_u128(n)),
                status,
                created_at: Utc.with_ymd_and_hms(2026, 5, 4, hour, 0, 0).unwrap(),
                ..order()
            };
            upsert(&connection, &OrderRecord::new(&order, None, false)).unwrap();
        };
        insert(1, Status::Accepted, 15);
        insert(2, Status::Filled, 11);
        insert(3, Status::PartiallyFilled, 13);
        insert(4, Status::Canceled, 12);
        insert(5, Status::Rejected, 12);
        insert(6, Status::Expired, 12);

        let unfinished = select_unfinished(&connection).unwrap();

        let ids: Vec<_> = unfinished.iter().map(|r| r.id.clone()).collect();
        assert_eq!(
            ids,
            vec![
                uuid::Uuid::from_u128(3).to_string(),
                uuid::Uuid::from_u128(1).to_string()
            ]
        );
    }

    #[test]
    fn upsert_keeps_existing_slippage_when_new_value_is_null() {
        let connection = connection();
        let mut with_slippage = OrderRecord::new(&order(), Some(100.0), false);
        with_slippage.slippage_bps = Some(12.5);
        upsert(&connection, &with_slippage).expect("first upsert");
        let without = OrderRecord::new(&order(), None, false);

        upsert(&connection, &without).expect("second upsert");
        let found = find(&connection, &without.id).unwrap().unwrap();

        assert_eq!(found.slippage_bps, Some(12.5));
    }
}
