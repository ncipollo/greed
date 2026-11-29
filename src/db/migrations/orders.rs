use crate::db::migrations::Migration;

/// Orders greed has placed, recorded so execution quality can be reviewed later. Alpaca reports no
/// slippage, so greed stores the `reference_price` it saw at submission and derives `slippage_bps`
/// from it once the order fills. Exactly one of `quantity` and `notional` is set, mirroring
/// `Amount`.
pub(super) const MIGRATION: Migration = Migration {
    version: 6,
    sql: "CREATE TABLE orders (
        id VARCHAR PRIMARY KEY,
        symbol VARCHAR NOT NULL,
        asset_class VARCHAR NOT NULL,
        side VARCHAR NOT NULL,
        order_type VARCHAR NOT NULL,
        time_in_force VARCHAR NOT NULL,
        status VARCHAR NOT NULL,
        quantity DOUBLE,
        notional DOUBLE,
        filled_quantity DOUBLE NOT NULL,
        limit_price DOUBLE,
        stop_price DOUBLE,
        created_at TIMESTAMP NOT NULL,
        submitted_at TIMESTAMP,
        filled_at TIMESTAMP,
        reference_price DOUBLE,
        average_fill_price DOUBLE,
        slippage_bps DOUBLE,
        is_simulated BOOLEAN NOT NULL
    )",
};

#[cfg(test)]
mod test {
    use crate::db::migrations::apply;
    use duckdb::Connection;

    #[test]
    fn apply_creates_orders_table() {
        let connection = Connection::open_in_memory().expect("in-memory connection");

        apply(&connection).expect("apply should succeed");

        connection
            .execute(
                "INSERT INTO orders (
                    id, symbol, asset_class, side, order_type, time_in_force, status,
                    filled_quantity, created_at, is_simulated
                ) VALUES (
                    'abc', 'VTI', 'us_equity', 'buy', 'market', 'day', 'new',
                    0.0, CURRENT_TIMESTAMP, false
                )",
                [],
            )
            .expect("orders table should accept an insert");
    }

    #[test]
    fn apply_rejects_duplicate_order_ids() {
        let connection = Connection::open_in_memory().expect("in-memory connection");
        apply(&connection).expect("apply should succeed");
        let insert = "INSERT INTO orders (
                id, symbol, asset_class, side, order_type, time_in_force, status,
                filled_quantity, created_at, is_simulated
            ) VALUES (
                'abc', 'VTI', 'us_equity', 'buy', 'market', 'day', 'new',
                0.0, CURRENT_TIMESTAMP, false
            )";
        connection.execute(insert, []).expect("first insert");

        let second = connection.execute(insert, []);

        assert!(second.is_err());
    }
}
