use rusqlite::Row;
use serde::{Deserialize, Serialize};

use crate::models::sql_enum;
use crate::money::Minor;

sql_enum!(PaymentMethod {
    Cash => "cash",
    Card => "card",
    Other => "other",
});

/// A POS transaction header. Totals (quantity/amount/cost/profit) are
/// computed and stored at checkout time from the sale's line items —
/// see `services::sales_service` — not recomputed on the fly, so
/// historical reports stay accurate even if item prices change later.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Sale {
    /// UUIDv7 string (since migration 024).
    pub id: String,
    /// UUID of the waiter who made the sale.
    pub waiter_id: String,
    pub user_id: Option<String>,

    pub total_quantity: i64,
    /// Money in minor units (see `crate::money`): 19.99 is stored as 1999.
    pub total_amount: Minor,
    pub total_cost: Minor,
    pub total_profit: Minor,

    pub payment_method: PaymentMethod,

    /// Waiter receivable flag: false = still owed to the business.
    pub is_settled: bool,
    pub settled_at: Option<String>,

    /// Reversal (void) flag. A reversed sale is kept for audit history but
    /// excluded from every revenue/cost/profit calculation and from waiter
    /// receivables. See `sales_service::reverse_sale` for the 24-hour rule.
    pub is_reversed: bool,
    pub reversed_at: Option<String>,

    pub note: Option<String>,
    pub created_at: String,
    pub updated_at: String,

    // Sync columns. Rows from before the sync work have restaurant_id/device_id = None.
    pub restaurant_id: Option<String>,
    pub device_id: Option<String>,
    /// Soft delete marker; deleted sales are hidden from lists.
    pub deleted_at: Option<String>,
}

impl Sale {
    pub fn from_row(row: &Row) -> rusqlite::Result<Self> {
        Ok(Sale {
            id: row.get("id")?,
            waiter_id: row.get("waiter_id")?,
            user_id: row.get("user_id")?,
            total_quantity: row.get("total_quantity")?,
            total_amount: row.get("total_amount")?,
            total_cost: row.get("total_cost")?,
            total_profit: row.get("total_profit")?,
            payment_method: row.get("payment_method")?,
            is_settled: row.get("is_settled")?,
            settled_at: row.get("settled_at")?,
            is_reversed: row.get("is_reversed")?,
            reversed_at: row.get("reversed_at")?,
            note: row.get("note")?,
            created_at: row.get("created_at")?,
            updated_at: row.get("updated_at")?,
            restaurant_id: row.get("restaurant_id")?,
            device_id: row.get("device_id")?,
            deleted_at: row.get("deleted_at")?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_sale() -> Sale {
        Sale {
            id: "0190-sale".into(),
            waiter_id: "0190-waiter".into(),
            user_id: Some("user-1".into()),
            total_quantity: 3,
            total_amount: 6000,
            total_cost: 1500,
            total_profit: 4500,
            payment_method: PaymentMethod::Card,
            is_settled: false,
            settled_at: None,
            is_reversed: false,
            reversed_at: None,
            note: None,
            created_at: "".into(),
            updated_at: "".into(),
            restaurant_id: None,
            device_id: None,
            deleted_at: None,
        }
    }

    #[test]
    fn ids_are_strings_and_serialise_as_strings() {
        let json = serde_json::to_value(base_sale()).unwrap();
        assert_eq!(json["id"], "0190-sale");
        assert_eq!(json["waiter_id"], "0190-waiter");
        assert_eq!(json["user_id"], "user-1");
        assert_eq!(json["payment_method"], "card");
        assert!(json.get("waiter_uuid").is_none(), "the P1-15 bridge field is gone");
    }

    #[test]
    fn from_row_reads_uuid_columns_and_sync_columns() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::database::migrations::run(&conn).unwrap();
        conn.execute("INSERT INTO waiters(id, full_name) VALUES ('w-1', 'Ann')", []).unwrap();
        conn.execute(
            "INSERT INTO sales(id, waiter_id, total_quantity, total_amount, payment_method, is_reversed, reversed_at, restaurant_id, device_id)
             VALUES ('sale-1', 'w-1', 2, 20, 'cash', 1, '2026-01-01 00:00:00', 'r1', 'd1')",
            [],
        )
        .unwrap();
        let sale = conn.query_row("SELECT * FROM sales WHERE id = 'sale-1'", [], Sale::from_row).unwrap();
        assert_eq!((sale.id.as_str(), sale.waiter_id.as_str()), ("sale-1", "w-1"));
        assert_eq!((sale.total_quantity, sale.total_amount), (2, 20));
        assert!(sale.is_reversed && sale.reversed_at.is_some() && !sale.is_settled);
        assert_eq!(sale.restaurant_id.as_deref(), Some("r1"));
        assert_eq!(sale.device_id.as_deref(), Some("d1"));
        assert!(sale.deleted_at.is_none() && sale.user_id.is_none());
    }
}
