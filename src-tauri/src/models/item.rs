use rusqlite::Row;
use serde::{Deserialize, Serialize};

use crate::errors::{AppError, AppResult};
use crate::models::sql_enum;
use crate::money::Minor;

sql_enum!(ItemType {
    ReadyMade => "ready_made",
    Cookable => "cookable",
});

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Item {
    /// UUIDv7 string (since migration 019).
    pub id: String,
    /// UUID of the category (since migration 019).
    pub category_id: Option<String>,
    pub name: String,
    #[serde(rename = "type")]
    pub item_type: ItemType,
    /// Required for `ReadyMade`, must be `None` for `Cookable` — mirrors
    /// the DB CHECK constraint in 001_initial.sql. `validate()` enforces
    /// this in application code too, so the UI gets a clear message
    /// instead of a raw SQLite constraint error.
    /// Money in minor units (see `crate::money`).
    pub purchase_cost: Option<Minor>,
    pub selling_price: Minor,
    pub is_active: bool,
    pub created_at: String,
    pub updated_at: String,
    pub restaurant_id: Option<String>,
    pub device_id: Option<String>,
    /// Soft delete marker; deleted items are hidden from lists.
    pub deleted_at: Option<String>,
}

impl Item {
    pub fn from_row(row: &Row) -> rusqlite::Result<Self> {
        Ok(Item {
            id: row.get("id")?,
            category_id: row.get("category_id")?,
            name: row.get("name")?,
            item_type: row.get("type")?,
            purchase_cost: row.get("purchase_cost")?,
            selling_price: row.get("selling_price")?,
            is_active: row.get("is_active")?,
            created_at: row.get("created_at")?,
            updated_at: row.get("updated_at")?,
            restaurant_id: row.get("restaurant_id")?,
            device_id: row.get("device_id")?,
            deleted_at: row.get("deleted_at")?,
        })
    }

    /// Mirrors the DB-level CHECK constraint: ready-made items must carry
    /// a purchase cost; cookable items must not (their cost comes from
    /// raw materials, tracked separately).
    pub fn validate(&self) -> AppResult<()> {
        match (self.item_type, self.purchase_cost) {
            (ItemType::ReadyMade, None) => Err(AppError::Validation(
                "ready-made items must have a purchase cost".into(),
            )),
            (ItemType::Cookable, Some(_)) => Err(AppError::Validation(
                "cookable items must not have a purchase cost — cost is tracked via raw materials"
                    .into(),
            )),
            _ => {
                if self.selling_price < 0 {
                    return Err(AppError::Validation("selling price cannot be negative".into()));
                }
                if let Some(cost) = self.purchase_cost {
                    if cost < 0 {
                        return Err(AppError::Validation("purchase cost cannot be negative".into()));
                    }
                }
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_item() -> Item {
        Item {
            id: "0190-test".into(),
            category_id: None,
            name: "Test".into(),
            item_type: ItemType::ReadyMade,
            purchase_cost: Some(100),
            selling_price: 200,
            is_active: true,
            created_at: "".into(),
            updated_at: "".into(),
            restaurant_id: None,
            device_id: None,
            deleted_at: None,
        }
    }

    #[test]
    fn ready_made_without_cost_is_rejected() {
        let mut item = base_item();
        item.purchase_cost = None;
        assert!(item.validate().is_err());
    }

    #[test]
    fn cookable_with_cost_is_rejected() {
        let mut item = base_item();
        item.item_type = ItemType::Cookable;
        item.purchase_cost = Some(100);
        assert!(item.validate().is_err());
    }

    #[test]
    fn cookable_without_cost_is_valid() {
        let mut item = base_item();
        item.item_type = ItemType::Cookable;
        item.purchase_cost = None;
        assert!(item.validate().is_ok());
    }

    #[test]
    fn ready_made_with_cost_is_valid() {
        assert!(base_item().validate().is_ok());
    }

    #[test]
    fn category_id_is_a_string_and_serialises_as_one() {
        let mut item = base_item();
        item.category_id = Some("cat-uuid".into());
        let json = serde_json::to_value(&item).unwrap();
        assert_eq!(json["id"], "0190-test");
        assert_eq!(json["category_id"], "cat-uuid");
        assert_eq!(json["type"], "ready_made");
    }

    #[test]
    fn from_row_reads_uuid_columns_and_sync_columns() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::database::migrations::run(&conn).unwrap();
        conn.execute("INSERT INTO categories(id, name) VALUES ('cat-1', 'Drinks')", []).unwrap();
        conn.execute(
            "INSERT INTO items(id, category_id, name, type, purchase_cost, selling_price, restaurant_id, device_id)
             VALUES ('item-1', 'cat-1', 'Cola', 'ready_made', 50, 200, 'r1', 'd1')",
            [],
        )
        .unwrap();
        let item = conn.query_row("SELECT * FROM items WHERE id = 'item-1'", [], Item::from_row).unwrap();
        assert_eq!(item.id, "item-1");
        assert_eq!((item.purchase_cost, item.selling_price), (Some(50), 200));
        assert_eq!(item.category_id.as_deref(), Some("cat-1"));
        assert_eq!(item.restaurant_id.as_deref(), Some("r1"));
        assert_eq!(item.device_id.as_deref(), Some("d1"));
        assert!(item.deleted_at.is_none());
    }
}
