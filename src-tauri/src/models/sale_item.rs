use rusqlite::Row;
use serde::{Deserialize, Serialize};

use crate::models::item::ItemType;
use crate::money::Minor;

/// A single line within a sale. Snapshots the item's name/type/price/cost
/// at the moment of sale so later edits to the item catalog never rewrite
/// historical receipts (see 002_sales.sql).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaleItem {
    /// UUIDv7 string (since migration 025).
    pub id: String,
    /// UUID of the sale this line belongs to.
    pub sale_id: String,
    /// UUID of the item sold (the snapshot columns below keep what it looked like).
    pub item_id: String,

    pub item_name: String,
    pub item_type: ItemType,

    pub quantity: i64,
    /// Money fields are minor units (see `crate::money`).
    pub unit_price: Minor,
    /// Populated only for ready-made items (snapshot of purchase_cost).
    /// `None` for cookable items — their true cost lives in raw materials.
    pub unit_cost: Option<Minor>,

    pub line_total: Minor,
    pub line_cost: Minor,

    pub created_at: String,

    // Sync columns. Rows from before the sync work have restaurant_id/device_id = None.
    pub restaurant_id: Option<String>,
    pub device_id: Option<String>,
    /// Soft delete marker; deleted lines are hidden from receipts and reports.
    pub deleted_at: Option<String>,
}

impl SaleItem {
    pub fn from_row(row: &Row) -> rusqlite::Result<Self> {
        Ok(SaleItem {
            id: row.get("id")?,
            sale_id: row.get("sale_id")?,
            item_id: row.get("item_id")?,
            item_name: row.get("item_name")?,
            item_type: row.get("item_type")?,
            quantity: row.get("quantity")?,
            unit_price: row.get("unit_price")?,
            unit_cost: row.get("unit_cost")?,
            line_total: row.get("line_total")?,
            line_cost: row.get("line_cost")?,
            created_at: row.get("created_at")?,
            restaurant_id: row.get("restaurant_id")?,
            device_id: row.get("device_id")?,
            deleted_at: row.get("deleted_at")?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_strings_and_serialise_as_strings() {
        let line = SaleItem {
            id: "0190-line".into(),
            sale_id: "0190-sale".into(),
            item_id: "0190-item".into(),
            item_name: "Cola".into(),
            item_type: ItemType::ReadyMade,
            quantity: 3,
            unit_price: 200,
            unit_cost: Some(50),
            line_total: 600,
            line_cost: 150,
            created_at: "".into(),
            restaurant_id: None,
            device_id: None,
            deleted_at: None,
        };
        let json = serde_json::to_value(&line).unwrap();
        assert_eq!(json["id"], "0190-line");
        assert_eq!(json["sale_id"], "0190-sale");
        assert_eq!(json["item_id"], "0190-item");
        assert_eq!(json["item_type"], "ready_made");
    }

    #[test]
    fn from_row_reads_uuid_columns_snapshot_and_sync_columns() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::database::migrations::run(&conn).unwrap();
        conn.execute("INSERT INTO waiters(id, full_name) VALUES ('w-1', 'Ann')", []).unwrap();
        conn.execute("INSERT INTO items(id, name, type, selling_price) VALUES ('item-1', 'Steak', 'cookable', 900)", []).unwrap();
        conn.execute("INSERT INTO sales(id, waiter_id) VALUES ('sale-1', 'w-1')", []).unwrap();
        conn.execute(
            "INSERT INTO sale_items(id, sale_id, item_id, item_name, item_type, quantity, unit_price, unit_cost, line_total, line_cost, restaurant_id, device_id)
             VALUES ('line-1', 'sale-1', 'item-1', 'Steak', 'cookable', 2, 900, NULL, 1800, 0, 'r1', 'd1')",
            [],
        )
        .unwrap();
        let line = conn.query_row("SELECT * FROM sale_items WHERE id = 'line-1'", [], SaleItem::from_row).unwrap();
        assert_eq!((line.id.as_str(), line.sale_id.as_str(), line.item_id.as_str()), ("line-1", "sale-1", "item-1"));
        assert_eq!((line.quantity, line.unit_cost, line.line_total), (2, None, 1800));
        assert_eq!(line.restaurant_id.as_deref(), Some("r1"));
        assert_eq!(line.device_id.as_deref(), Some("d1"));
        assert!(line.deleted_at.is_none());
    }
}
