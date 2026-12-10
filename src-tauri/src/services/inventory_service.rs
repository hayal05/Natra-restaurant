//! Categories and items catalog.
//!
//! Enforces the ready-made vs. cookable rule at the application layer
//! (via `NewItem::validate`) before it ever reaches the database, so
//! callers get a clear validation message instead of a raw SQL error.

use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use crate::errors::{AppError, AppResult};
use crate::ids::new_id;
use crate::models::{Category, Item, ItemType};
use crate::money::Minor;
use crate::services::settings_service;
use crate::sync::{queue::Operation, record_change};

// ── Categories ──────────────────────────────────────────────

pub fn create_category(conn: &Connection, name: &str, description: Option<&str>) -> AppResult<Category> {
    let name = name.trim();
    if name.is_empty() {
        return Err(AppError::Validation("category name is required".into()));
    }
    let settings = settings_service::get_settings(conn)?;
    let id = new_id();
    let tx = conn.unchecked_transaction()?;
    tx.execute(
        "INSERT INTO categories (id, name, description, restaurant_id, device_id) VALUES (?1, ?2, ?3, ?4, ?5)",
        rusqlite::params![id, name, description, settings.restaurant_id, settings.device_id],
    )?;
    record_change(&tx, "categories", &id, Operation::Insert)?;
    let category = tx.query_row("SELECT * FROM categories WHERE id = ?1", [&id], Category::from_row)?;
    tx.commit()?;
    Ok(category)
}

/// Live categories only (soft-deleted rows are hidden).
pub fn list_categories(conn: &Connection) -> AppResult<Vec<Category>> {
    let mut stmt = conn.prepare("SELECT * FROM categories WHERE deleted_at IS NULL ORDER BY name")?;
    let rows = stmt.query_map([], Category::from_row)?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

// ── Items ──────────────────────────────────────────────

#[derive(Debug, Clone, Deserialize)]
pub struct NewItem {
    /// Category UUID.
    pub category_id: Option<String>,
    pub name: String,
    pub item_type: ItemType,
    /// Minor units (see `crate::money`): 2.50 is sent as 250.
    pub purchase_cost: Option<Minor>,
    pub selling_price: Minor,
}

impl NewItem {
    fn validate(&self) -> AppResult<()> {
        if self.name.trim().is_empty() {
            return Err(AppError::Validation("item name is required".into()));
        }
        if self.selling_price < 0 {
            return Err(AppError::Validation("selling price cannot be negative".into()));
        }
        match (self.item_type, self.purchase_cost) {
            (ItemType::ReadyMade, None) => Err(AppError::Validation(
                "ready-made items must have a purchase cost".into(),
            )),
            (ItemType::Cookable, Some(_)) => Err(AppError::Validation(
                "cookable items must not have a purchase cost — cost is tracked via raw materials"
                    .into(),
            )),
            (ItemType::ReadyMade, Some(cost)) if cost < 0 => {
                Err(AppError::Validation("purchase cost cannot be negative".into()))
            }
            _ => Ok(()),
        }
    }
}

pub fn create_item(conn: &Connection, new_item: NewItem) -> AppResult<Item> {
    new_item.validate()?;

    if let Some(category_id) = &new_item.category_id {
        let exists: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM categories WHERE id = ?1 AND deleted_at IS NULL)",
            [category_id],
            |r| r.get(0),
        )?;
        if !exists {
            return Err(AppError::NotFound(format!("category {category_id}")));
        }
    }

    let settings = settings_service::get_settings(conn)?;
    let id = new_id();
    let tx = conn.unchecked_transaction()?;
    tx.execute(
        "INSERT INTO items (id, category_id, name, type, purchase_cost, selling_price, restaurant_id, device_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        rusqlite::params![
            id,
            new_item.category_id,
            new_item.name.trim(),
            new_item.item_type,
            new_item.purchase_cost,
            new_item.selling_price,
            settings.restaurant_id,
            settings.device_id,
        ],
    )?;
    record_change(&tx, "items", &id, Operation::Insert)?;
    let item = tx.query_row("SELECT * FROM items WHERE id = ?1", [&id], Item::from_row)?;
    tx.commit()?;
    Ok(item)
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ItemFilter {
    pub only_active: bool,
    pub item_type: Option<ItemType>,
    pub category_id: Option<String>,
}

pub fn list_items(conn: &Connection, filter: ItemFilter) -> AppResult<Vec<Item>> {
    let mut sql = String::from("SELECT * FROM items WHERE deleted_at IS NULL");
    if filter.only_active {
        sql.push_str(" AND is_active = 1");
    }
    if filter.item_type.is_some() {
        sql.push_str(" AND type = ?1");
    }
    if filter.category_id.is_some() {
        sql.push_str(if filter.item_type.is_some() { " AND category_id = ?2" } else { " AND category_id = ?1" });
    }
    sql.push_str(" ORDER BY name");

    let mut stmt = conn.prepare(&sql)?;
    let rows = match (filter.item_type, filter.category_id.as_deref()) {
        (Some(t), Some(c)) => stmt.query_map(rusqlite::params![t, c], Item::from_row)?,
        (Some(t), None) => stmt.query_map(rusqlite::params![t], Item::from_row)?,
        (None, Some(c)) => stmt.query_map(rusqlite::params![c], Item::from_row)?,
        (None, None) => stmt.query_map([], Item::from_row)?,
    };
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

pub fn set_item_active(conn: &Connection, item_id: &str, is_active: bool) -> AppResult<()> {
    let settings = settings_service::get_settings(conn)?;
    let tx = conn.unchecked_transaction()?;
    let affected = tx.execute(
        "UPDATE items SET is_active = ?1, updated_at = datetime('now'),
                device_id = COALESCE(?3, device_id), restaurant_id = COALESCE(?4, restaurant_id)
         WHERE id = ?2 AND deleted_at IS NULL",
        rusqlite::params![is_active, item_id, settings.device_id, settings.restaurant_id],
    )?;
    if affected == 0 {
        return Err(AppError::NotFound(format!("item {item_id}")));
    }
    record_change(&tx, "items", item_id, Operation::Update)?;
    tx.commit()?;
    Ok(())
}

/// Update selling price (and, for ready-made items, purchase cost).
/// Re-validates the ready-made/cookable rule after applying changes.
pub fn update_item_pricing(
    conn: &Connection,
    item_id: &str,
    selling_price: Minor,
    purchase_cost: Option<Minor>,
) -> AppResult<Item> {
    let existing = conn
        .query_row("SELECT * FROM items WHERE id = ?1 AND deleted_at IS NULL", [item_id], Item::from_row)
        .map_err(|_| AppError::NotFound(format!("item {item_id}")))?;

    let updated = Item {
        selling_price,
        purchase_cost,
        ..existing
    };
    updated.validate()?;

    let settings = settings_service::get_settings(conn)?;
    let tx = conn.unchecked_transaction()?;
    tx.execute(
        "UPDATE items SET selling_price = ?1, purchase_cost = ?2, updated_at = datetime('now'),
                device_id = COALESCE(?4, device_id), restaurant_id = COALESCE(?5, restaurant_id)
         WHERE id = ?3",
        rusqlite::params![selling_price, purchase_cost, item_id, settings.device_id, settings.restaurant_id],
    )?;
    record_change(&tx, "items", item_id, Operation::Update)?;
    let item = tx.query_row("SELECT * FROM items WHERE id = ?1", [item_id], Item::from_row)?;
    tx.commit()?;
    Ok(item)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::migrations;

    fn db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        migrations::run(&conn).unwrap();
        conn
    }

    #[test]
    fn ready_made_without_cost_is_rejected_before_hitting_db() {
        let conn = db();
        let result = create_item(&conn, NewItem {
            category_id: None,
            name: "Cola".into(),
            item_type: ItemType::ReadyMade,
            purchase_cost: None,
            selling_price: 200,
        });
        assert!(matches!(result, Err(AppError::Validation(_))));
    }

    #[test]
    fn cookable_with_cost_is_rejected() {
        let conn = db();
        let result = create_item(&conn, NewItem {
            category_id: None,
            name: "Grilled Chicken".into(),
            item_type: ItemType::Cookable,
            purchase_cost: Some(200),
            selling_price: 800,
        });
        assert!(matches!(result, Err(AppError::Validation(_))));
    }

    #[test]
    fn valid_items_are_created_and_filterable() {
        let conn = db();
        create_item(&conn, NewItem {
            category_id: None, name: "Cola".into(), item_type: ItemType::ReadyMade,
            purchase_cost: Some(50), selling_price: 200,
        }).unwrap();
        create_item(&conn, NewItem {
            category_id: None, name: "Grilled Chicken".into(), item_type: ItemType::Cookable,
            purchase_cost: None, selling_price: 800,
        }).unwrap();

        let all = list_items(&conn, ItemFilter::default()).unwrap();
        assert_eq!(all.len(), 2);

        let cookable_only = list_items(&conn, ItemFilter { item_type: Some(ItemType::Cookable), ..Default::default() }).unwrap();
        assert_eq!(cookable_only.len(), 1);
        assert_eq!(cookable_only[0].name, "Grilled Chicken");
    }

    #[test]
    fn update_pricing_reenforces_the_rule() {
        let conn = db();
        let cola = create_item(&conn, NewItem {
            category_id: None, name: "Cola".into(), item_type: ItemType::ReadyMade,
            purchase_cost: Some(50), selling_price: 200,
        }).unwrap();

        // Trying to strip the purchase cost from a ready-made item must fail.
        let result = update_item_pricing(&conn, &cola.id, 250, None);
        assert!(result.is_err());

        // A valid update goes through.
        let updated = update_item_pricing(&conn, &cola.id, 250, Some(60)).unwrap();
        assert_eq!(updated.selling_price, 250);
        assert_eq!(updated.purchase_cost, Some(60));
    }

    #[test]
    fn category_gets_uuid_and_sync_columns() {
        let conn = db();
        let c = create_category(&conn, "  Drinks ", Some("cold")).unwrap();
        assert_eq!(c.id.len(), 36);
        assert_eq!(c.name, "Drinks");
        assert_eq!(c.description.as_deref(), Some("cold"));
        assert!(c.deleted_at.is_none());
        let s = settings_service::get_settings(&conn).unwrap();
        assert_eq!(c.device_id, s.device_id);
        assert_eq!(c.restaurant_id, s.restaurant_id);
    }

    #[test]
    fn blank_category_name_is_rejected() {
        let conn = db();
        assert!(matches!(create_category(&conn, "   ", None), Err(AppError::Validation(_))));
    }

    #[test]
    fn categories_list_sorted_and_hide_deleted() {
        let conn = db();
        let b = create_category(&conn, "Beer", None).unwrap();
        create_category(&conn, "Appetizers", None).unwrap();
        let names: Vec<_> = list_categories(&conn).unwrap().into_iter().map(|c| c.name).collect();
        assert_eq!(names, vec!["Appetizers", "Beer"]);
        conn.execute("UPDATE categories SET deleted_at = datetime('now') WHERE id = ?1", [&b.id]).unwrap();
        let names: Vec<_> = list_categories(&conn).unwrap().into_iter().map(|c| c.name).collect();
        assert_eq!(names, vec!["Appetizers"]);
    }

    #[test]
    fn duplicate_live_name_fails_but_deleted_name_can_be_reused() {
        let conn = db();
        let a = create_category(&conn, "Soups", None).unwrap();
        assert!(create_category(&conn, "Soups", None).is_err());
        conn.execute("UPDATE categories SET deleted_at = datetime('now') WHERE id = ?1", [&a.id]).unwrap();
        assert!(create_category(&conn, "Soups", None).is_ok());
    }

    fn cola(category_id: Option<String>) -> NewItem {
        NewItem {
            category_id, name: "Cola".into(), item_type: ItemType::ReadyMade,
            purchase_cost: Some(50), selling_price: 200,
        }
    }

    #[test]
    fn item_gets_uuid_sync_columns_and_trimmed_name() {
        let conn = db();
        let mut n = cola(None);
        n.name = "  Cola ".into();
        let it = create_item(&conn, n).unwrap();
        assert_eq!(it.id.len(), 36);
        assert_eq!(it.name, "Cola");
        let s = settings_service::get_settings(&conn).unwrap();
        assert_eq!(it.device_id, s.device_id);
        assert_eq!(it.restaurant_id, s.restaurant_id);
        assert!(it.deleted_at.is_none());
    }

    #[test]
    fn item_in_a_category_and_unknown_or_deleted_category_is_rejected() {
        let conn = db();
        let drinks = create_category(&conn, "Drinks", None).unwrap();
        let it = create_item(&conn, cola(Some(drinks.id.clone()))).unwrap();
        assert_eq!(it.category_id.as_deref(), Some(drinks.id.as_str()));

        assert!(matches!(create_item(&conn, cola(Some("nope".into()))), Err(AppError::NotFound(_))));
        conn.execute("UPDATE categories SET deleted_at = datetime('now') WHERE id = ?1", [&drinks.id]).unwrap();
        assert!(matches!(create_item(&conn, cola(Some(drinks.id))), Err(AppError::NotFound(_))));
    }

    #[test]
    fn list_filters_by_category_and_hides_deleted_items() {
        let conn = db();
        let drinks = create_category(&conn, "Drinks", None).unwrap();
        let a = create_item(&conn, cola(Some(drinks.id.clone()))).unwrap();
        create_item(&conn, NewItem { name: "Water".into(), ..cola(None) }).unwrap();

        let in_drinks = list_items(&conn, ItemFilter { category_id: Some(drinks.id.clone()), ..Default::default() }).unwrap();
        assert_eq!(in_drinks.len(), 1);
        assert_eq!(in_drinks[0].id, a.id);

        let both = list_items(&conn, ItemFilter { item_type: Some(ItemType::ReadyMade), category_id: Some(drinks.id.clone()), ..Default::default() }).unwrap();
        assert_eq!(both.len(), 1);

        conn.execute("UPDATE items SET deleted_at = datetime('now') WHERE id = ?1", [&a.id]).unwrap();
        assert_eq!(list_items(&conn, ItemFilter::default()).unwrap().len(), 1);
    }

    #[test]
    fn set_active_by_uuid_and_unknown_or_deleted_item_is_not_found() {
        let conn = db();
        let it = create_item(&conn, cola(None)).unwrap();
        set_item_active(&conn, &it.id, false).unwrap();
        let only_active = list_items(&conn, ItemFilter { only_active: true, ..Default::default() }).unwrap();
        assert!(only_active.is_empty());
        assert!(matches!(set_item_active(&conn, "missing", true), Err(AppError::NotFound(_))));
        conn.execute("UPDATE items SET deleted_at = datetime('now') WHERE id = ?1", [&it.id]).unwrap();
        assert!(matches!(set_item_active(&conn, &it.id, true), Err(AppError::NotFound(_))));
        assert!(matches!(update_item_pricing(&conn, &it.id, 3.0, Some(1.0)), Err(AppError::NotFound(_))));
    }

    #[test]
    fn each_catalog_write_queues_exactly_one_outbox_row_or_nothing() {
        let conn = db();
        let queued = || crate::sync::queue::pending(&conn, 100).unwrap();
        let cola = |name: &str| NewItem {
            category_id: None, name: name.into(), item_type: ItemType::ReadyMade,
            purchase_cost: Some(50), selling_price: 200,
        };

        create_category(&conn, "Drinks", None).unwrap();
        let item = create_item(&conn, cola("Cola")).unwrap();
        set_item_active(&conn, &item.id, false).unwrap();
        update_item_pricing(&conn, &item.id, 250, Some(60)).unwrap();
        let tables: Vec<String> = queued().into_iter().map(|e| e.table_name).collect();
        assert_eq!(tables, ["categories", "items", "items", "items"]);

        // If queuing fails, the catalog write must roll back with it.
        conn.execute_batch("CREATE TRIGGER fail_queue BEFORE INSERT ON sync_queue BEGIN SELECT RAISE(ABORT, 'x'); END;").unwrap();
        assert!(create_category(&conn, "Food", None).is_err());
        assert!(create_item(&conn, cola("Ghost")).is_err());
        assert!(update_item_pricing(&conn, &item.id, 999, Some(60)).is_err());
        assert!(set_item_active(&conn, &item.id, true).is_err());
        assert_eq!(list_categories(&conn).unwrap().len(), 1);
        let items = list_items(&conn, ItemFilter::default()).unwrap();
        assert_eq!((items.len(), items[0].selling_price, queued().len()), (1, 250, 4));
        assert!(list_items(&conn, ItemFilter { only_active: true, ..Default::default() }).unwrap().is_empty());
    }
}
