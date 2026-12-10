//! Apply what was pulled AND move the cursor, as one unit (P3-21).
//!
//! `apply_and_advance` opens ONE local transaction, applies the changes (`apply::apply_changes`),
//! moves `settings.sync_cursor` to the page set's `next_cursor`, and commits. The cursor is
//! written inside the same transaction as the data, so it can only ever be seen as moved when the
//! changes are really in the database:
//! - any failure (a bad change, a foreign key left dangling, the commit itself) rolls everything
//!   back and the cursor keeps its old value, so the next cycle fetches the same changes again;
//! - a crash at any moment leaves either the old state or the new state, never a mix.
//! Applying is idempotent (policies, P3-20), so fetching the same changes twice is harmless.
//!
//! An empty result still moves the cursor: a server page made only of this device's own changes
//! has nothing to apply but its `next_cursor` must be remembered, or the same range is scanned
//! again every cycle.

use rusqlite::Connection;

use crate::errors::AppResult;

use super::apply::{self, ApplySummary};
use super::cursor;
use super::pull::Fetched;

/// All-or-nothing: apply `fetched.changes` and store `fetched.next_cursor`. On `Err` nothing has
/// changed (data and cursor are as before the call).
pub fn apply_and_advance(conn: &mut Connection, fetched: &Fetched) -> AppResult<ApplySummary> {
    let tx = conn.transaction()?;
    let summary = apply::apply_changes(&tx, &fetched.changes)?;
    cursor::advance(&tx, fetched.next_cursor)?;
    tx.commit()?;
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::migrations;
    use crate::sync::queue;
    use crate::sync::transport::PullChange;
    use serde_json::json;

    fn db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        migrations::run(&conn).unwrap();
        conn
    }

    fn waiter_change(seq: i64, id: &str, name: &str) -> PullChange {
        PullChange {
            seq,
            table_name: "waiters".into(),
            record_id: id.into(),
            op: "insert".into(),
            payload: json!({
                "id": id, "full_name": name, "phone": null, "profile_photo": null, "is_active": 1,
                "created_at": "2026-12-01 08:00:00", "updated_at": "2026-12-08 09:00:00",
                "restaurant_id": "r-1", "device_id": "other", "deleted_at": null
            }),
            device_id: Some("other".into()),
            created_at: None,
        }
    }

    fn fetched(changes: Vec<PullChange>, next_cursor: i64) -> Fetched {
        Fetched { changes, next_cursor, latest_seq: next_cursor, pages: 1 }
    }

    fn waiter_count(conn: &Connection) -> i64 {
        conn.query_row("SELECT COUNT(*) FROM waiters", [], |r| r.get(0)).unwrap()
    }

    #[test]
    fn success_applies_the_changes_and_moves_the_cursor_together() {
        let mut conn = db();
        let queued = conn.query_row("SELECT COUNT(*) FROM sync_queue", [], |r| r.get::<_, i64>(0)).unwrap();
        let s = apply_and_advance(&mut conn, &fetched(vec![waiter_change(11, "w1", "Abel"), waiter_change(12, "w2", "Bethel")], 12)).unwrap();
        assert_eq!(s.inserted, 2);
        assert_eq!(waiter_count(&conn), 2);
        assert_eq!(cursor::read(&conn).unwrap(), 12);
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM sync_queue", [], |r| r.get::<_, i64>(0)).unwrap(), queued);
        assert!(queue::pending(&conn, 100).unwrap().iter().all(|e| e.record_id != "w1"));
    }

    #[test]
    fn a_failing_change_keeps_the_old_cursor_and_the_old_data() {
        let mut conn = db();
        cursor::advance(&conn, 10).unwrap();
        let bad = PullChange { table_name: "no_such_table".into(), ..waiter_change(12, "x", "X") };
        let err = apply_and_advance(&mut conn, &fetched(vec![waiter_change(11, "w1", "Abel"), bad], 12)).unwrap_err();
        assert!(err.to_string().contains("not synced"), "{err}");
        assert_eq!(cursor::read(&conn).unwrap(), 10, "the cursor did not move");
        assert_eq!(waiter_count(&conn), 0, "the good change was rolled back with the bad one");
    }

    #[test]
    fn a_dangling_foreign_key_keeps_the_old_cursor() {
        use crate::models::ItemType;
        use crate::services::inventory_service::{self, NewItem};
        // An item whose category never arrives.
        let src = db();
        let cat = inventory_service::create_category(&src, "Drinks", None).unwrap();
        let item = inventory_service::create_item(&src, NewItem {
            category_id: Some(cat.id), name: "Cola".into(), item_type: ItemType::ReadyMade,
            purchase_cost: Some(100), selling_price: 200,
        }).unwrap();
        let entry = queue::pending(&src, 100).unwrap().into_iter().find(|e| e.record_id == item.id).unwrap();
        let payload: serde_json::Value = serde_json::from_str(entry.payload.as_deref().unwrap()).unwrap();

        let mut conn = db();
        cursor::advance(&conn, 3).unwrap();
        let change = PullChange { seq: 4, table_name: "items".into(), record_id: item.id.clone(), op: "insert".into(), payload, device_id: None, created_at: None };
        assert!(apply_and_advance(&mut conn, &fetched(vec![change], 4)).is_err());
        assert_eq!(cursor::read(&conn).unwrap(), 3);
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM items WHERE id = ?1", [&item.id], |r| r.get(0)).unwrap();
        assert_eq!(n, 0);
    }

    #[test]
    fn nothing_to_apply_still_moves_the_cursor_past_skipped_own_changes() {
        let mut conn = db();
        let s = apply_and_advance(&mut conn, &fetched(vec![], 40)).unwrap();
        assert_eq!(s, ApplySummary::default());
        assert_eq!(cursor::read(&conn).unwrap(), 40);
    }

    #[test]
    fn the_cursor_never_moves_backwards_through_this_path() {
        let mut conn = db();
        cursor::advance(&conn, 50).unwrap();
        apply_and_advance(&mut conn, &fetched(vec![], 30)).unwrap();
        assert_eq!(cursor::read(&conn).unwrap(), 50);
    }

    #[test]
    fn after_a_failure_the_same_changes_apply_cleanly_on_the_next_try() {
        let mut conn = db();
        let good = waiter_change(11, "w1", "Abel");
        let bad = PullChange { op: "upsert".into(), ..waiter_change(12, "w2", "Bad") };
        assert!(apply_and_advance(&mut conn, &fetched(vec![good.clone(), bad], 12)).is_err());
        // the next cycle fetches again from the old cursor, now without the bad change
        apply_and_advance(&mut conn, &fetched(vec![good.clone()], 12)).unwrap();
        // and a repeated delivery of the same page is harmless
        apply_and_advance(&mut conn, &fetched(vec![good], 12)).unwrap();
        assert_eq!((waiter_count(&conn), cursor::read(&conn).unwrap()), (1, 12));
    }

    #[test]
    fn the_cursor_and_the_data_survive_a_restart_together() {
        let dir = std::env::temp_dir().join(format!("natra-commit-{}", crate::ids::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("natra.db");
        {
            let mut c = Connection::open(&path).unwrap();
            migrations::run(&c).unwrap();
            apply_and_advance(&mut c, &fetched(vec![waiter_change(5, "w1", "Abel")], 5)).unwrap();
        }
        {
            let c = Connection::open(&path).unwrap();
            migrations::run(&c).unwrap();
            assert_eq!((waiter_count(&c), cursor::read(&c).unwrap()), (1, 5));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
