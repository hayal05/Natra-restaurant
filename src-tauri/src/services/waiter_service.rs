//! Waiter management and receivables.
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use crate::errors::{AppError, AppResult};
use crate::ids::new_id;
use crate::models::{Sale, SaleItem, Waiter};
use crate::money::Minor;
use crate::services::settings_service;
use crate::sync::{queue::Operation, record_change};

pub fn create_waiter(conn: &Connection, full_name: &str, phone: Option<&str>, profile_photo: Option<&str>) -> AppResult<Waiter> {
    if full_name.trim().is_empty() { return Err(AppError::Validation("waiter name is required".into())); }
    let settings = settings_service::get_settings(conn)?;
    let id = new_id();
    let tx = conn.unchecked_transaction()?;
    tx.execute(
        "INSERT INTO waiters (id, full_name, phone, profile_photo, restaurant_id, device_id) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        rusqlite::params![id, full_name.trim(), phone, profile_photo, settings.restaurant_id, settings.device_id],
    )?;
    record_change(&tx, "waiters", &id, Operation::Insert)?;
    let waiter = tx.query_row("SELECT * FROM waiters WHERE id = ?1", [&id], Waiter::from_row)?;
    tx.commit()?;
    Ok(waiter)
}

pub fn list_waiters(conn: &Connection, only_active: bool) -> AppResult<Vec<Waiter>> {
    let sql = if only_active { "SELECT * FROM waiters WHERE deleted_at IS NULL AND is_active = 1 ORDER BY full_name" } else { "SELECT * FROM waiters WHERE deleted_at IS NULL ORDER BY full_name" };
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map([], Waiter::from_row)?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

pub fn set_waiter_active(conn: &Connection, waiter_id: &str, is_active: bool) -> AppResult<()> {
    let settings = settings_service::get_settings(conn)?;
    let tx = conn.unchecked_transaction()?;
    let affected = tx.execute(
        "UPDATE waiters SET is_active = ?1, updated_at = datetime('now'), device_id = COALESCE(?3, device_id), restaurant_id = COALESCE(?4, restaurant_id) WHERE id = ?2 AND deleted_at IS NULL",
        rusqlite::params![is_active, waiter_id, settings.device_id, settings.restaurant_id],
    )?;
    if affected == 0 { return Err(AppError::NotFound(format!("waiter {waiter_id}"))); }
    record_change(&tx, "waiters", waiter_id, Operation::Update)?;
    tx.commit()?;
    Ok(())
}

/// What a waiter owes, in minor units (exact integer sum of open sales).
pub fn get_receivable(conn: &Connection, waiter_id: &str) -> AppResult<Minor> {
    // Reversed sales never counted as owed by the waiter in the first place.
    let total: Option<Minor> = conn.query_row(
        "SELECT SUM(total_amount) FROM sales WHERE waiter_id = ?1 AND deleted_at IS NULL AND is_settled = 0 AND is_reversed = 0",
        [waiter_id],
        |row| row.get(0),
    )?;
    Ok(total.unwrap_or(0))
}

/// The individual sales that make up a waiter's current receivable — same
/// `is_settled = 0 AND is_reversed = 0` filter as `get_receivable`, just
/// returning the rows instead of the sum, so the UI can show *which*
/// transactions the outstanding amount comes from.
pub fn list_receivable_sales(conn: &Connection, waiter_id: &str) -> AppResult<Vec<Sale>> {
    let mut stmt = conn.prepare(&format!(
        "{} WHERE sales.waiter_id = ?1 AND sales.deleted_at IS NULL AND sales.is_settled = 0 AND sales.is_reversed = 0 ORDER BY sales.created_at DESC",
        crate::services::sales_service::SALE_SELECT
    ))?;
    let rows = stmt.query_map([waiter_id], Sale::from_row)?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

/// The individual line items behind a waiter's current receivable — same
/// `is_settled = 0 AND is_reversed = 0` filter as `get_receivable`, joined
/// down to item level so the UI can show what was actually sold, its unit
/// price, and when, instead of just a per-sale total.
pub fn list_receivable_sale_items(conn: &Connection, waiter_id: &str) -> AppResult<Vec<SaleItem>> {
    let mut stmt = conn.prepare(
        "SELECT sale_items.* FROM sale_items \
         JOIN sales ON sales.id = sale_items.sale_id \
         WHERE sales.waiter_id = ?1 AND sales.deleted_at IS NULL AND sale_items.deleted_at IS NULL \
           AND sales.is_settled = 0 AND sales.is_reversed = 0 \
         ORDER BY sales.created_at DESC, sale_items.id ASC",
    )?;
    let rows = stmt.query_map([waiter_id], SaleItem::from_row)?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WaiterReceivable { pub waiter: Waiter, pub receivable: Minor }

pub fn list_receivables(conn: &Connection) -> AppResult<Vec<WaiterReceivable>> {
    let waiters = list_waiters(conn, true)?;
    waiters.into_iter().map(|w| { let receivable = get_receivable(conn, &w.id)?; Ok(WaiterReceivable { waiter: w, receivable }) }).collect()
}

pub fn settle_waiter(conn: &Connection, waiter_id: &str) -> AppResult<usize> {
    let settings = settings_service::get_settings(conn)?;
    let tx = conn.unchecked_transaction()?;
    // Remember which sales are about to change, to queue each one.
    let ids: Vec<String> = tx
        .prepare("SELECT id FROM sales WHERE waiter_id = ?1 AND deleted_at IS NULL AND is_settled = 0")?
        .query_map([waiter_id], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let affected = tx.execute(
        "UPDATE sales SET is_settled = 1, settled_at = datetime('now'), \
                device_id = COALESCE(?2, device_id), restaurant_id = COALESCE(?3, restaurant_id) \
         WHERE waiter_id = ?1 AND deleted_at IS NULL AND is_settled = 0",
        rusqlite::params![waiter_id, settings.device_id, settings.restaurant_id],
    )?;
    for id in &ids {
        record_change(&tx, "sales", id, Operation::Update)?;
    }
    tx.commit()?;
    Ok(affected)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::Db;

    fn conn() -> Connection {
        let db = Db::init_in_memory().unwrap();
        // Db's connection is a Mutex; tests only need the connection itself.
        db.0.into_inner().unwrap()
    }

    fn sale(conn: &Connection, waiter: &Waiter, amount: Minor, settled: i64, reversed: i64) {
        conn.execute(
            "INSERT INTO sales(waiter_id, total_amount, is_settled, is_reversed, created_at) \
             VALUES (?1, ?2, ?3, ?4, '2026-01-05 10:00:00')",
            rusqlite::params![waiter.id, amount, settled, reversed],
        )
        .unwrap();
    }

    #[test]
    fn create_generates_a_uuid_v7_and_sets_sync_columns() {
        let conn = conn();
        let w = create_waiter(&conn, "  Alex ", Some("0911"), None).unwrap();
        assert_eq!(w.id.len(), 36);
        assert_eq!(w.id.as_bytes()[14], b'7', "UUID version nibble");
        assert_eq!(w.full_name, "Alex");
        assert_eq!(w.phone.as_deref(), Some("0911"));
        assert!(w.is_active);
        let s = settings_service::get_settings(&conn).unwrap();
        assert_eq!(w.device_id, s.device_id);
        assert!(w.device_id.is_some());
        assert_eq!(w.restaurant_id, s.restaurant_id);
        assert!(w.deleted_at.is_none());
    }

    #[test]
    fn create_gives_each_waiter_a_different_id_and_rejects_blank_names() {
        let conn = conn();
        let a = create_waiter(&conn, "A", None, None).unwrap();
        let b = create_waiter(&conn, "B", None, None).unwrap();
        assert_ne!(a.id, b.id);
        assert!(create_waiter(&conn, "   ", None, None).is_err());
    }

    #[test]
    fn list_filters_active_and_hides_soft_deleted() {
        let conn = conn();
        let a = create_waiter(&conn, "Ann", None, None).unwrap();
        let b = create_waiter(&conn, "Bob", None, None).unwrap();
        let c = create_waiter(&conn, "Cy", None, None).unwrap();
        set_waiter_active(&conn, &b.id, false).unwrap();
        conn.execute("UPDATE waiters SET deleted_at = datetime('now') WHERE id = ?1", [&c.id]).unwrap();
        let all: Vec<String> = list_waiters(&conn, false).unwrap().into_iter().map(|w| w.full_name).collect();
        let active: Vec<String> = list_waiters(&conn, true).unwrap().into_iter().map(|w| w.full_name).collect();
        assert_eq!(all, vec!["Ann", "Bob"]);
        assert_eq!(active, vec!["Ann"]);
        let _ = a;
    }

    #[test]
    fn set_active_toggles_and_unknown_id_is_not_found() {
        let conn = conn();
        let w = create_waiter(&conn, "Ann", None, None).unwrap();
        set_waiter_active(&conn, &w.id, false).unwrap();
        assert!(!list_waiters(&conn, false).unwrap()[0].is_active);
        set_waiter_active(&conn, &w.id, true).unwrap();
        assert!(list_waiters(&conn, false).unwrap()[0].is_active);
        assert!(matches!(set_waiter_active(&conn, "no-such-id", true), Err(AppError::NotFound(_))));
    }

    #[test]
    fn receivable_counts_only_unsettled_unreversed_sales_of_that_waiter() {
        let conn = conn();
        let a = create_waiter(&conn, "Ann", None, None).unwrap();
        let b = create_waiter(&conn, "Bob", None, None).unwrap();
        sale(&conn, &a, 10, 0, 0);
        sale(&conn, &a, 5, 0, 0);
        sale(&conn, &a, 100, 1, 0); // settled
        sale(&conn, &a, 200, 0, 1); // reversed
        sale(&conn, &b, 7, 0, 0);
        assert_eq!(get_receivable(&conn, &a.id).unwrap(), 15);
        assert_eq!(get_receivable(&conn, &b.id).unwrap(), 7);
        assert_eq!(get_receivable(&conn, "no-such-id").unwrap(), 0);
        assert_eq!(list_receivable_sales(&conn, &a.id).unwrap().len(), 2);
        let totals = list_receivables(&conn).unwrap();
        assert_eq!(totals.len(), 2);
        assert_eq!(totals.iter().find(|r| r.waiter.id == b.id).unwrap().receivable, 7);
    }

    #[test]
    fn settle_only_touches_that_waiters_unsettled_sales() {
        let conn = conn();
        let a = create_waiter(&conn, "Ann", None, None).unwrap();
        let b = create_waiter(&conn, "Bob", None, None).unwrap();
        sale(&conn, &a, 10, 0, 0);
        sale(&conn, &a, 5, 0, 0);
        sale(&conn, &b, 7, 0, 0);
        assert_eq!(settle_waiter(&conn, &a.id).unwrap(), 2);
        assert_eq!(settle_waiter(&conn, &a.id).unwrap(), 0, "second settle is a no-op");
        assert_eq!(get_receivable(&conn, &a.id).unwrap(), 0);
        assert_eq!(get_receivable(&conn, &b.id).unwrap(), 7);
    }

    #[test]
    fn deleted_sales_are_not_receivable_and_are_not_settled() {
        let conn = conn();
        let a = create_waiter(&conn, "Ann", None, None).unwrap();
        sale(&conn, &a, 10, 0, 0);
        sale(&conn, &a, 50, 0, 0);
        conn.execute("UPDATE sales SET deleted_at = datetime('now') WHERE total_amount = 50", []).unwrap();
        assert_eq!(get_receivable(&conn, &a.id).unwrap(), 10);
        assert_eq!(list_receivable_sales(&conn, &a.id).unwrap().len(), 1);
        assert_eq!(settle_waiter(&conn, &a.id).unwrap(), 1);
        let still_open: i64 = conn
            .query_row("SELECT COUNT(*) FROM sales WHERE is_settled = 0", [], |r| r.get(0))
            .unwrap();
        assert_eq!(still_open, 1, "the deleted sale stays untouched");
    }

    #[test]
    fn settle_marks_time_and_stamps_sync_columns() {
        let conn = conn();
        let a = create_waiter(&conn, "Ann", None, None).unwrap();
        sale(&conn, &a, 10, 0, 0);
        settle_waiter(&conn, &a.id).unwrap();
        let (settled, at, device, restaurant): (i64, Option<String>, Option<String>, Option<String>) = conn
            .query_row(
                "SELECT is_settled, settled_at, device_id, restaurant_id FROM sales WHERE waiter_id = ?1",
                [&a.id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        let s = settings_service::get_settings(&conn).unwrap();
        assert_eq!(settled, 1);
        assert!(at.is_some());
        assert_eq!(device, s.device_id);
        assert_eq!(restaurant, s.restaurant_id);
    }

    #[test]
    fn receivable_items_follow_the_same_filter_with_uuid_ids() {
        use crate::models::ItemType;
        use crate::services::inventory_service::{self, NewItem};
        use crate::services::sales_service::{checkout, CartLine, CheckoutRequest};
        use crate::models::PaymentMethod;

        let mut conn = conn();
        let a = create_waiter(&conn, "Ann", None, None).unwrap();
        let b = create_waiter(&conn, "Bob", None, None).unwrap();
        let cola = inventory_service::create_item(&conn, NewItem {
            category_id: None, name: "Cola".into(), item_type: ItemType::ReadyMade,
            purchase_cost: Some(50), selling_price: 200,
        }).unwrap();
        let mut sell = |w: &Waiter, qty: i64| {
            checkout(&mut conn, CheckoutRequest {
                waiter_id: w.id.clone(), user_id: None, payment_method: PaymentMethod::Cash,
                lines: vec![CartLine { item_id: cola.id.clone(), quantity: qty }], note: None,
            }).unwrap()
        };
        let first = sell(&a, 3);
        let second = sell(&a, 1);
        sell(&b, 5);

        let items = list_receivable_sale_items(&conn, &a.id).unwrap();
        assert_eq!(items.len(), 2);
        assert!(items.iter().all(|i| i.item_id == cola.id));
        let sale_ids: Vec<&str> = items.iter().map(|i| i.sale_id.as_str()).collect();
        assert!(sale_ids.contains(&first.sale.id.as_str()) && sale_ids.contains(&second.sale.id.as_str()));
        assert_eq!(get_receivable(&conn, &a.id).unwrap(), 800);

        settle_waiter(&conn, &a.id).unwrap();
        assert!(list_receivable_sale_items(&conn, &a.id).unwrap().is_empty());
        assert_eq!(list_receivable_sale_items(&conn, &b.id).unwrap().len(), 1);
    }

    #[test]
    fn each_waiter_write_queues_exactly_one_outbox_row_or_nothing() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::database::migrations::run(&conn).unwrap();
        let queued = || crate::sync::queue::pending(&conn, 100).unwrap();

        let waiter = create_waiter(&conn, "Alex", None, None).unwrap();
        assert_eq!(queued().len(), 1);
        set_waiter_active(&conn, &waiter.id, false).unwrap();
        let entries = queued();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[1].operation, crate::sync::queue::Operation::Update);
        assert!(set_waiter_active(&conn, "nope", true).is_err());
        assert_eq!(queued().len(), 2);

        // If queuing fails, the waiter write must roll back with it.
        conn.execute_batch("CREATE TRIGGER fail_queue BEFORE INSERT ON sync_queue BEGIN SELECT RAISE(ABORT, 'x'); END;").unwrap();
        assert!(create_waiter(&conn, "Ghost", None, None).is_err());
        assert!(set_waiter_active(&conn, &waiter.id, true).is_err());
        let rows = list_waiters(&conn, false).unwrap();
        assert_eq!((rows.len(), list_waiters(&conn, true).unwrap().len()), (1, 0));
    }
}
