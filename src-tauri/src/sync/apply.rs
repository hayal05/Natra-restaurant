//! Apply pulled changes to the local tables (P3-18).
//!
//! `apply_changes` runs inside the CALLER's transaction (P3-21 adds the cursor move and the
//! commit): everything here commits or rolls back together, and nothing here commits.
//!
//! WITHOUT ENQUEUEING. Queueing is explicit in this app (`record_change` is called by the
//! services), and this module never calls it, so a pulled change can never come back as an
//! outbox entry and bounce between devices. A test checks that `sync_queue` is untouched.
//!
//! "APPLYING REMOTE" MODE. The server already enforced the business rules when it accepted the
//! change, so the local safety triggers must not judge it again:
//! - the closed-month guards (`trg_closed_month_*`, `trg_rm_closed_*`) would abort the whole
//!   transaction and wedge sync for good when this device closed a month that another device
//!   had already written into;
//! - the `trg_*_updated_at` triggers would overwrite the remote `updated_at` with "now", which
//!   makes the row look newer than it is and breaks last-write-wins on every device.
//! While applying, those triggers are dropped and re-created from their stored SQL, INSIDE the
//! same transaction. DDL is transactional in SQLite, so a rollback brings everything back too;
//! the triggers are also re-created on the error path. Foreign keys are deferred to the end of
//! the transaction, then checked explicitly so a broken set of changes fails with a readable
//! message before the commit. On top of that the changes are applied masters first
//! (`APPLY_ORDER`, P3-19), so a half-applied state never has a row without its parent.
//!
//! Rules per change (payloads are full snapshots, see docs/SYNC_PAYLOADS.md):
//! - `insert` / `update`: the row is created, or - when this device already has it - `policy::decide`
//!   says what happens (P3-20): replaced, left alone (`skipped_older`), replaced except for
//!   sticky columns such as an existing settlement or reversal (`kept_local`), or only the
//!   sticky facts taken over (`partial`).
//! - `delete` (only month-closing lines use it): the row is removed; a row already gone is fine.
//! - Columns that stay on this device (`record::is_local_only`) are never written, nor is
//!   `settings.restaurant_id` (adopted explicitly when joining, P3-28). Keys the local table has
//!   no column for (e.g. the server's `device_id` stamp) are ignored.

use rusqlite::types::Value as SqlValue;
use rusqlite::{types::ValueRef, OptionalExtension, Transaction};
use serde_json::{Map, Value};

use crate::errors::{AppError, AppResult};

use super::policy::{self, Decision};
use super::record::{is_local_only, SYNCABLE_TABLES};
use super::transport::PullChange;

/// What one `apply_changes` did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ApplySummary {
    pub inserted: usize,
    pub updated: usize,
    pub deleted: usize,
    /// The policy kept the local row as it is (it was newer, or the same copy again).
    pub skipped_older: usize,
    /// Row replaced, but some columns kept their local value (a sale's settlement / reversal).
    pub kept_local: usize,
    /// Only some columns were taken from the remote copy (a settlement the local sale lacked).
    pub partial: usize,
    /// A `delete` for a row this device does not have.
    pub skipped_missing: usize,
}

impl ApplySummary {
    /// Changes that altered or deliberately did not alter the local data, in total.
    pub fn total(&self) -> usize {
        self.inserted + self.updated + self.deleted + self.skipped_older + self.skipped_missing + self.kept_local + self.partial
    }
}

/// Tables in the order they are applied: every table comes after the tables it points to with a
/// foreign key (masters before sales). A test reads the real foreign keys from the database and
/// fails if a new relation is not respected here.
pub const APPLY_ORDER: &[&str] = &[
    // no foreign keys to other synced tables
    "settings", "users", "waiters", "categories", "raw_materials", "raw_material_month_closings", "expenses",
    // point at the tables above
    "items",                         // -> categories
    "raw_material_purchases",        // -> raw_materials
    "raw_material_month_closing_lines", // -> month closings, raw_materials
    "raw_material_closing_audit",    // -> month closings
    "sales",                         // -> waiters, users
    // point at the tables above
    "sale_items",                    // -> sales, items
];

fn table_rank(table: &str) -> usize {
    APPLY_ORDER.iter().position(|t| *t == table).unwrap_or(APPLY_ORDER.len())
}

/// The changes in apply order: by table (`APPLY_ORDER`), and for the SAME table exactly as the
/// server sent them (the sort is stable), so two edits of one row still apply oldest first.
/// A table this app does not know goes last (it is refused when reached).
pub fn sort_for_apply(changes: &[PullChange]) -> Vec<&PullChange> {
    let mut sorted: Vec<&PullChange> = changes.iter().collect();
    sorted.sort_by_key(|c| table_rank(&c.table_name));
    sorted
}

/// Apply `changes` in `APPLY_ORDER`. `Err` = something is wrong with a change or the data;
/// the caller must roll the transaction back (drop it) and keep its cursor.
pub fn apply_changes(tx: &Transaction, changes: &[PullChange]) -> AppResult<ApplySummary> {
    if changes.is_empty() {
        return Ok(ApplySummary::default());
    }
    tx.execute_batch("PRAGMA defer_foreign_keys = ON")?;

    let suspended = suspend_triggers(tx)?;
    let result = apply_all(tx, &sort_for_apply(changes));
    // Always put the triggers back, success or not (a rollback would too, but do not rely on it).
    let restored = restore_triggers(tx, &suspended);
    let summary = result?;
    restored?;

    check_foreign_keys(tx)?;
    Ok(summary)
}

fn apply_all(tx: &Transaction, changes: &[&PullChange]) -> AppResult<ApplySummary> {
    let mut summary = ApplySummary::default();
    for change in changes.iter().copied() {
        apply_one(tx, change, &mut summary).map_err(|e| {
            AppError::Sync(format!(
                "could not apply change {} ({} {}): {e}",
                change.seq, change.table_name, change.record_id
            ))
        })?;
    }
    Ok(summary)
}

fn apply_one(tx: &Transaction, change: &PullChange, summary: &mut ApplySummary) -> AppResult<()> {
    let table = SYNCABLE_TABLES
        .iter()
        .copied()
        .find(|t| *t == change.table_name)
        .ok_or_else(|| AppError::Sync(format!("table {} is not synced (update the app?)", change.table_name)))?;
    let id = change.record_id.as_str();
    if id.is_empty() {
        return Err(AppError::Sync("the change has no record id".into()));
    }

    match change.op.as_str() {
        "delete" => {
            if table == "settings" {
                return Err(AppError::Sync("the settings row cannot be deleted".into()));
            }
            let n = tx.execute(&format!("DELETE FROM {table} WHERE id = ?1"), [id])?;
            if n == 0 {
                summary.skipped_missing += 1;
            } else {
                summary.deleted += 1;
            }
            Ok(())
        }
        "insert" | "update" => upsert(tx, table, id, &change.payload, summary),
        other => Err(AppError::Sync(format!("unknown operation `{other}`"))),
    }
}

fn upsert(tx: &Transaction, table: &str, id: &str, payload: &Value, summary: &mut ApplySummary) -> AppResult<()> {
    let object = payload
        .as_object()
        .ok_or_else(|| AppError::Sync("the payload is not a JSON object".into()))?;
    if object.get("updated_at").and_then(Value::as_str).is_none() {
        return Err(AppError::Sync("the payload has no updated_at".into()));
    }

    let local_columns = table_columns(tx, table)?;
    let mut columns: Vec<&str> = Vec::new();
    let mut values: Vec<SqlValue> = Vec::new();
    for (key, value) in object {
        if key == "id"
            || !local_columns.iter().any(|c| c == key)
            || is_local_only(table, key)
            || (table == "settings" && key == "restaurant_id")
        {
            continue;
        }
        columns.push(key);
        values.push(json_to_sql(key, value)?);
    }

    let local = load_row(tx, table, id)?;

    match local {
        Some(local_row) => {
            let mut sets: Vec<(&str, SqlValue)> = columns.into_iter().zip(values).collect();
            match policy::decide(table, &local_row, object) {
                Decision::Skip => {
                    summary.skipped_older += 1;
                    return Ok(());
                }
                Decision::Apply { keep_local } => {
                    if !keep_local.is_empty() {
                        sets.retain(|(c, _)| !keep_local.iter().any(|k| k == c));
                        summary.kept_local += 1;
                    } else {
                        summary.updated += 1;
                    }
                }
                Decision::ApplyOnly { columns: only } => {
                    sets.retain(|(c, _)| only.iter().any(|k| k == c));
                    summary.partial += 1;
                }
            }
            // A password change that arrives from another device (P3-32): the person may already
            // have typed the NEW password here, been refused by the old hash and be locked out.
            // The lockout counters are local-only, so the pull would not clear them; do it now,
            // and only when the hash really differs (a replay must not erase real failed attempts).
            let hash_changed = table == "users"
                && sets.iter().any(|(c, v)| {
                    *c == "password_hash"
                        && matches!(v, SqlValue::Text(t)
                            if local_row.get("password_hash").and_then(Value::as_str) != Some(t.as_str()))
                });
            if !sets.is_empty() {
                let marks: Vec<String> =
                    sets.iter().enumerate().map(|(i, (c, _))| format!("\"{c}\" = ?{}", i + 1)).collect();
                let sql = format!("UPDATE {table} SET {} WHERE id = ?{}", marks.join(", "), sets.len() + 1);
                let mut params: Vec<SqlValue> = sets.into_iter().map(|(_, v)| v).collect();
                params.push(SqlValue::Text(id.to_string()));
                tx.execute(&sql, rusqlite::params_from_iter(params.iter()))?;
                if hash_changed {
                    tx.execute(
                        "UPDATE users SET failed_login_attempts = 0, locked_until = NULL WHERE id = ?1",
                        [id],
                    )?;
                }
            }
        }
        None => {
            let mut names = vec!["\"id\"".to_string()];
            names.extend(columns.iter().map(|c| format!("\"{c}\"")));
            let marks: Vec<String> = (1..=names.len()).map(|i| format!("?{i}")).collect();
            let sql = format!("INSERT INTO {table} ({}) VALUES ({})", names.join(", "), marks.join(", "));
            let mut all = vec![SqlValue::Text(id.to_string())];
            all.extend(values);
            tx.execute(&sql, rusqlite::params_from_iter(all.iter()))?;
            summary.inserted += 1;
        }
    }
    Ok(())
}

/// The local row as a JSON object (column -> value), or `None` when this device does not have it.
fn load_row(tx: &Transaction, table: &str, id: &str) -> AppResult<Option<Map<String, Value>>> {
    let mut stmt = tx.prepare(&format!("SELECT * FROM {table} WHERE id = ?1"))?;
    let names: Vec<String> = stmt.column_names().iter().map(|c| c.to_string()).collect();
    let row = stmt
        .query_row([id], |r| {
            let mut map = Map::new();
            for (i, name) in names.iter().enumerate() {
                let v = match r.get_ref(i)? {
                    ValueRef::Null | ValueRef::Blob(_) => Value::Null,
                    ValueRef::Integer(n) => Value::from(n),
                    ValueRef::Real(x) => Value::from(x),
                    ValueRef::Text(t) => Value::from(String::from_utf8_lossy(t).into_owned()),
                };
                map.insert(name.clone(), v);
            }
            Ok(map)
        })
        .optional()?;
    Ok(row)
}

fn json_to_sql(column: &str, value: &Value) -> AppResult<SqlValue> {
    Ok(match value {
        Value::Null => SqlValue::Null,
        Value::Bool(b) => SqlValue::Integer(*b as i64),
        Value::Number(n) => match n.as_i64() {
            Some(i) => SqlValue::Integer(i),
            None => SqlValue::Real(
                n.as_f64().ok_or_else(|| AppError::Sync(format!("column {column}: number out of range")))?,
            ),
        },
        Value::String(s) => SqlValue::Text(s.clone()),
        Value::Array(_) | Value::Object(_) => {
            return Err(AppError::Sync(format!("column {column}: nested JSON is not a column value")))
        }
    })
}

/// Column names of a syncable table (the name comes from `SYNCABLE_TABLES`, never from input).
fn table_columns(tx: &Transaction, table: &str) -> AppResult<Vec<String>> {
    let mut stmt = tx.prepare(&format!("PRAGMA table_info(\"{table}\")"))?;
    let names = stmt.query_map([], |r| r.get::<_, String>(1))?.collect::<Result<Vec<_>, _>>()?;
    Ok(names)
}

// ------------------------------------------------------------ "applying remote" mode

/// Triggers that must not run while remote changes are applied (see the module notes), found by
/// name on the syncable tables so any rebuilt/renamed definition is picked up from the database.
fn suspend_triggers(tx: &Transaction) -> AppResult<Vec<(String, String)>> {
    let tables = SYNCABLE_TABLES.iter().map(|t| format!("'{t}'")).collect::<Vec<_>>().join(", ");
    let sql = format!(
        "SELECT name, sql FROM sqlite_master
         WHERE type = 'trigger' AND tbl_name IN ({tables})
           AND (name LIKE 'trg\\_%\\_updated\\_at' ESCAPE '\\'
                OR name LIKE 'trg\\_closed\\_month\\_%' ESCAPE '\\'
                OR name LIKE 'trg\\_rm\\_closed\\_%' ESCAPE '\\')
         ORDER BY name"
    );
    let found: Vec<(String, String)> = {
        let mut stmt = tx.prepare(&sql)?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        rows.collect::<Result<Vec<_>, _>>()?
    };
    for (name, _) in &found {
        tx.execute_batch(&format!("DROP TRIGGER \"{name}\""))?;
    }
    Ok(found)
}

fn restore_triggers(tx: &Transaction, suspended: &[(String, String)]) -> AppResult<()> {
    for (_, sql) in suspended {
        tx.execute_batch(&format!("{sql};"))?;
    }
    Ok(())
}

fn check_foreign_keys(tx: &Transaction) -> AppResult<()> {
    let mut stmt = tx.prepare("PRAGMA foreign_key_check")?;
    let mut rows = stmt.query([])?;
    if let Some(row) = rows.next()? {
        let table: String = row.get(0)?;
        let parent: String = row.get(2)?;
        return Err(AppError::Sync(format!(
            "the pulled changes leave a row of {table} pointing to a missing row of {parent}"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::migrations;
    use crate::services::{financial_service, waiter_service};
    use crate::sync::queue;
    use rusqlite::Connection;
    use serde_json::json;

    fn db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        migrations::run(&conn).unwrap();
        conn
    }

    fn change(seq: i64, table: &str, id: &str, op: &str, payload: Value) -> PullChange {
        PullChange {
            seq,
            table_name: table.into(),
            record_id: id.into(),
            op: op.into(),
            payload,
            device_id: Some("other-device".into()),
            created_at: None,
        }
    }

    fn waiter_payload(id: &str, name: &str, updated: &str) -> Value {
        json!({
            "id": id, "full_name": name, "phone": null, "profile_photo": null, "is_active": 1,
            "created_at": "2026-12-01 08:00:00", "updated_at": updated,
            "restaurant_id": "r-1", "device_id": "other-device", "deleted_at": null
        })
    }

    fn queue_count(conn: &Connection) -> i64 {
        conn.query_row("SELECT COUNT(*) FROM sync_queue", [], |r| r.get(0)).unwrap()
    }

    fn apply(conn: &mut Connection, changes: &[PullChange]) -> AppResult<ApplySummary> {
        let tx = conn.transaction().unwrap();
        let summary = apply_changes(&tx, changes)?;
        tx.commit().unwrap();
        Ok(summary)
    }

    fn trigger_sql(conn: &Connection) -> Vec<(String, String)> {
        let mut stmt = conn.prepare("SELECT name, sql FROM sqlite_master WHERE type = 'trigger' ORDER BY name").unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().collect::<Result<_, _>>().unwrap()
    }

    #[test]
    fn a_new_row_is_inserted_and_nothing_is_queued() {
        let mut conn = db();
        let before = queue_count(&conn);
        let s = apply(&mut conn, &[change(1, "waiters", "w-remote", "insert", waiter_payload("w-remote", "Remote Abel", "2026-12-08 09:00:00"))]).unwrap();
        assert_eq!((s.inserted, s.updated), (1, 0));
        let name: String = conn.query_row("SELECT full_name FROM waiters WHERE id = 'w-remote'", [], |r| r.get(0)).unwrap();
        assert_eq!(name, "Remote Abel");
        assert_eq!(queue_count(&conn), before, "applying must create no outbox rows");
        assert!(queue::pending(&conn, 100).unwrap().iter().all(|e| e.record_id != "w-remote"));
    }

    #[test]
    fn a_newer_remote_update_replaces_the_row_and_keeps_the_remote_updated_at() {
        let mut conn = db();
        let w = waiter_service::create_waiter(&conn, "Local Name", None, None).unwrap();
        let before = queue_count(&conn);
        let s = apply(&mut conn, &[change(1, "waiters", &w.id, "update", waiter_payload(&w.id, "Renamed Remotely", "2099-01-01 00:00:00"))]).unwrap();
        assert_eq!((s.inserted, s.updated), (0, 1));
        let (name, updated): (String, String) = conn
            .query_row("SELECT full_name, updated_at FROM waiters WHERE id = ?1", [&w.id], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        assert_eq!((name.as_str(), updated.as_str()), ("Renamed Remotely", "2099-01-01 00:00:00"));
        assert_eq!(queue_count(&conn), before);
    }

    #[test]
    fn an_older_remote_copy_loses_and_the_local_row_is_untouched() {
        let mut conn = db();
        let w = waiter_service::create_waiter(&conn, "Local Name", None, None).unwrap();
        let s = apply(&mut conn, &[change(1, "waiters", &w.id, "update", waiter_payload(&w.id, "Stale Remote", "2000-01-01 00:00:00"))]).unwrap();
        assert_eq!((s.updated, s.skipped_older), (0, 1));
        let name: String = conn.query_row("SELECT full_name FROM waiters WHERE id = ?1", [&w.id], |r| r.get(0)).unwrap();
        assert_eq!(name, "Local Name");
    }

    #[test]
    fn the_same_change_applied_twice_gives_the_same_data() {
        let mut conn = db();
        let c = change(1, "waiters", "w-twice", "insert", waiter_payload("w-twice", "Twice", "2026-12-08 09:00:00"));
        apply(&mut conn, &[c.clone()]).unwrap();
        let s = apply(&mut conn, &[c]).unwrap();
        assert_eq!((s.inserted, s.updated), (0, 1), "a tie favours the remote copy");
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM waiters WHERE id = 'w-twice'", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1);
    }

    #[test]
    fn local_only_columns_and_unknown_keys_are_not_written() {
        let mut conn = db();
        let device_before: Option<String> = conn.query_row("SELECT device_id FROM settings WHERE id = 1", [], |r| r.get(0)).unwrap();
        let restaurant_before: Option<String> = conn.query_row("SELECT restaurant_id FROM settings WHERE id = 1", [], |r| r.get(0)).unwrap();
        conn.execute("UPDATE settings SET sync_cursor = 5, sync_host = 'db.local' WHERE id = 1", []).unwrap();
        let payload = json!({
            "id": 1, "restaurant_name": "Pulled Name", "updated_at": "2099-01-01 00:00:00",
            "device_id": "someone-else", "restaurant_id": "other-restaurant", "sync_cursor": 999, "sync_host": "evil",
            "backup_enabled": 1, "column_from_a_newer_app": "x"
        });
        let s = apply(&mut conn, &[change(1, "settings", "1", "update", payload)]).unwrap();
        assert_eq!(s.updated, 1);
        let (name, device, restaurant, cursor, host): (String, Option<String>, Option<String>, i64, String) = conn
            .query_row(
                "SELECT restaurant_name, device_id, restaurant_id, sync_cursor, sync_host FROM settings WHERE id = 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .unwrap();
        assert_eq!(name, "Pulled Name");
        assert_eq!(device, device_before);
        assert_eq!(restaurant, restaurant_before);
        assert_eq!((cursor, host.as_str()), (5, "db.local"));
    }

    #[test]
    fn a_closed_month_does_not_block_a_remote_change_and_the_guards_come_back() {
        let mut conn = db();
        let e = financial_service::create_expense(&conn, "Rent", None, 1000, Some("2026-10-15 10:00:00"), None).unwrap();
        let snapshot = {
            let entry = queue::pending(&conn, 100).unwrap().into_iter().find(|x| x.record_id == e.id).unwrap();
            serde_json::from_str::<Value>(entry.payload.as_deref().unwrap()).unwrap()
        };
        conn.execute("INSERT INTO raw_material_month_closings(period_month,status,closed_at) VALUES('2026-10-01','closed',datetime('now'))", []).unwrap();
        let triggers_before = trigger_sql(&conn);
        // the local guard refuses a local edit...
        assert!(conn.execute("UPDATE expenses SET amount = 1 WHERE id = ?1", [&e.id]).is_err());

        let mut remote = snapshot.clone();
        remote["amount"] = json!(2500);
        remote["updated_at"] = json!("2099-01-01 00:00:00");
        let queued = queue_count(&conn);
        let s = apply(&mut conn, &[change(1, "expenses", &e.id, "update", remote)]).unwrap();
        assert_eq!(s.updated, 1);
        let (amount, updated): (i64, String) = conn
            .query_row("SELECT amount, updated_at FROM expenses WHERE id = ?1", [&e.id], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        assert_eq!((amount, updated.as_str()), (2500, "2099-01-01 00:00:00"));
        assert_eq!(queue_count(&conn), queued);

        // ...and still does afterwards: every trigger is back, with the same SQL.
        assert_eq!(trigger_sql(&conn), triggers_before);
        assert!(conn.execute("UPDATE expenses SET amount = 1 WHERE id = ?1", [&e.id]).is_err());
    }

    #[test]
    fn a_failure_rolls_everything_back_and_restores_the_triggers() {
        let mut conn = db();
        let triggers_before = trigger_sql(&conn);
        let waiters_before: i64 = conn.query_row("SELECT COUNT(*) FROM waiters", [], |r| r.get(0)).unwrap();
        let good = change(1, "waiters", "w-good", "insert", waiter_payload("w-good", "Good", "2026-12-08 09:00:00"));
        let bad = change(2, "no_such_table", "x", "insert", json!({"updated_at": "2026-12-08 09:00:00"}));
        {
            let tx = conn.transaction().unwrap();
            let err = apply_changes(&tx, &[good, bad]).unwrap_err().to_string();
            assert!(err.contains("change 2") && err.contains("not synced"), "{err}");
            // dropping `tx` = rollback
        }
        let waiters_after: i64 = conn.query_row("SELECT COUNT(*) FROM waiters", [], |r| r.get(0)).unwrap();
        assert_eq!(waiters_after, waiters_before, "the good change is rolled back with the bad one");
        assert_eq!(trigger_sql(&conn), triggers_before);
    }

    /// Snapshots of a real category and an item inside it, taken from the outbox of a scratch database.
    fn category_and_item_snapshots() -> (Value, Value, String, String) {
        use crate::models::ItemType;
        use crate::services::inventory_service::{self, NewItem};
        let src = db();
        let cat = inventory_service::create_category(&src, "Drinks", None).unwrap();
        let item = inventory_service::create_item(&src, NewItem {
            category_id: Some(cat.id.clone()),
            name: "Cola".into(),
            item_type: ItemType::ReadyMade,
            purchase_cost: Some(100),
            selling_price: 200,
        }).unwrap();
        let snap = |id: &str| {
            let e = queue::pending(&src, 100).unwrap().into_iter().find(|x| x.record_id == id).unwrap();
            serde_json::from_str::<Value>(e.payload.as_deref().unwrap()).unwrap()
        };
        (snap(&cat.id), snap(&item.id), cat.id, item.id)
    }

    #[test]
    fn child_before_parent_in_one_apply_is_fine() {
        // Foreign keys are deferred to the end of the transaction, so the order inside one apply
        // does not matter (and P3-19 sorts masters first anyway).
        let (cat, item, cat_id, item_id) = category_and_item_snapshots();
        let mut conn = db();
        let s = apply(&mut conn, &[
            change(1, "items", &item_id, "insert", item),
            change(2, "categories", &cat_id, "insert", cat),
        ]).unwrap();
        assert_eq!(s.inserted, 2);
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM items WHERE id = ?1 AND category_id = ?2", [&item_id, &cat_id], |r| r.get(0)).unwrap();
        assert_eq!(n, 1);
    }

    #[test]
    fn a_child_whose_parent_never_arrives_fails_before_the_commit() {
        let (_cat, item, _cat_id, item_id) = category_and_item_snapshots();
        let mut conn = db();
        let tx = conn.transaction().unwrap();
        let err = apply_changes(&tx, &[change(1, "items", &item_id, "insert", item)]).unwrap_err().to_string();
        assert!(err.contains("missing row of categories"), "{err}");
    }

    #[test]
    fn apply_order_lists_every_synced_table_once() {
        let mut listed: Vec<&str> = APPLY_ORDER.to_vec();
        listed.sort();
        let mut synced: Vec<&str> = SYNCABLE_TABLES.to_vec();
        synced.sort();
        assert_eq!(listed, synced);
    }

    #[test]
    fn apply_order_follows_every_real_foreign_key() {
        // Reads the foreign keys of the migrated database itself, so a relation added later
        // without updating APPLY_ORDER fails here.
        let conn = db();
        for table in SYNCABLE_TABLES {
            let mut stmt = conn.prepare(&format!("PRAGMA foreign_key_list(\"{table}\")")).unwrap();
            let parents: Vec<String> = stmt.query_map([], |r| r.get::<_, String>(2)).unwrap().collect::<Result<_, _>>().unwrap();
            for parent in parents {
                if parent == *table || !SYNCABLE_TABLES.contains(&parent.as_str()) {
                    continue;
                }
                assert!(
                    table_rank(&parent) < table_rank(table),
                    "{table} points to {parent}, so {parent} must come first in APPLY_ORDER"
                );
            }
        }
    }

    #[test]
    fn shuffled_input_is_sorted_masters_first_and_keeps_the_order_within_a_table() {
        // Two edits of the same waiter (seq 3 then 9), a sale line, its sale, item and category,
        // all in a scrambled order.
        let mk = |seq: i64, table: &str, id: &str| change(seq, table, id, "update", json!({}));
        let scrambled = vec![
            mk(8, "sale_items", "si1"),
            mk(9, "waiters", "w1"),
            mk(7, "items", "it1"),
            mk(6, "sales", "s1"),
            mk(5, "categories", "c1"),
            mk(3, "waiters", "w1"),
            mk(4, "raw_material_purchases", "p1"),
            mk(2, "raw_materials", "rm1"),
        ];
        let sorted = sort_for_apply(&scrambled);
        let ranks: Vec<usize> = sorted.iter().map(|c| table_rank(&c.table_name)).collect();
        assert!(ranks.windows(2).all(|w| w[0] <= w[1]), "not sorted by table: {ranks:?}");
        let seqs_of_w1: Vec<i64> = sorted.iter().filter(|c| c.table_name == "waiters").map(|c| c.seq).collect();
        assert_eq!(seqs_of_w1, vec![9, 3], "within a table the server's order is kept (stable sort)");
        let pos = |t: &str| sorted.iter().position(|c| c.table_name == t).unwrap();
        assert!(pos("categories") < pos("items"));
        assert!(pos("waiters") < pos("sales"));
        assert!(pos("sales") < pos("sale_items") && pos("items") < pos("sale_items"));
        assert!(pos("raw_materials") < pos("raw_material_purchases"));
    }

    #[test]
    fn any_permutation_of_a_real_parent_and_child_applies_cleanly() {
        let (cat, item, cat_id, item_id) = category_and_item_snapshots();
        for child_first in [true, false] {
            let mut conn = db();
            let (a, b) = (
                change(1, "categories", &cat_id, "insert", cat.clone()),
                change(2, "items", &item_id, "insert", item.clone()),
            );
            let list = if child_first { vec![b, a] } else { vec![a, b] };
            let s = apply(&mut conn, &list).unwrap();
            assert_eq!(s.inserted, 2);
        }
    }

    fn sale_payload(id: &str, note: &str, updated: &str, settled: Option<&str>) -> Value {
        json!({
            "id": id, "waiter_id": "w-sale", "user_id": null, "total_quantity": 1, "total_amount": 500,
            "total_cost": 200, "total_profit": 300, "payment_method": "cash",
            "is_settled": settled.is_some() as i64, "settled_at": settled, "note": note,
            "created_at": "2026-12-01 08:00:00", "updated_at": updated,
            "is_reversed": 0, "reversed_at": null, "restaurant_id": "r-1", "device_id": "other-device", "deleted_at": null
        })
    }

    fn sale_row(conn: &Connection, id: &str) -> (String, i64, Option<String>, String) {
        conn.query_row(
            "SELECT note, is_settled, settled_at, updated_at FROM sales WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap()
    }

    #[test]
    fn a_settled_sale_keeps_its_first_settlement_when_a_later_copy_arrives() {
        let mut conn = db();
        apply(&mut conn, &[
            change(1, "waiters", "w-sale", "insert", waiter_payload("w-sale", "Sale Waiter", "2026-12-01 08:00:00")),
            change(2, "sales", "s1", "insert", sale_payload("s1", "first", "2026-12-02 08:00:00", Some("2026-12-02 07:00:00"))),
        ]).unwrap();
        let s = apply(&mut conn, &[change(3, "sales", "s1", "update", sale_payload("s1", "edited elsewhere", "2026-12-05 08:00:00", Some("2026-12-04 07:00:00")))]).unwrap();
        assert_eq!((s.kept_local, s.updated), (1, 0));
        let (note, settled, settled_at, updated) = sale_row(&conn, "s1");
        assert_eq!(note, "edited elsewhere", "the other columns are taken");
        assert_eq!((settled, settled_at.as_deref()), (1, Some("2026-12-02 07:00:00")), "the first settlement stays");
        assert_eq!(updated, "2026-12-05 08:00:00");
    }

    #[test]
    fn a_newer_local_sale_still_takes_a_settlement_it_lacked_and_nothing_else() {
        let mut conn = db();
        apply(&mut conn, &[
            change(1, "waiters", "w-sale", "insert", waiter_payload("w-sale", "Sale Waiter", "2026-12-01 08:00:00")),
            change(2, "sales", "s2", "insert", sale_payload("s2", "local note", "2026-12-06 08:00:00", None)),
        ]).unwrap();
        let s = apply(&mut conn, &[change(3, "sales", "s2", "update", sale_payload("s2", "older note", "2026-12-03 08:00:00", Some("2026-12-03 07:00:00")))]).unwrap();
        assert_eq!((s.partial, s.updated, s.skipped_older), (1, 0, 0));
        let (note, settled, settled_at, updated) = sale_row(&conn, "s2");
        assert_eq!((note.as_str(), settled, settled_at.as_deref()), ("local note", 1, Some("2026-12-03 07:00:00")));
        assert_eq!(updated, "2026-12-06 08:00:00", "updated_at is not touched");
    }

    #[test]
    fn replaying_an_append_only_row_changes_nothing() {
        let mut conn = db();
        let e = financial_service::create_expense(&conn, "Fuel", None, 500, None, None).unwrap();
        let snapshot = {
            let entry = queue::pending(&conn, 100).unwrap().into_iter().find(|x| x.record_id == e.id).unwrap();
            serde_json::from_str::<Value>(entry.payload.as_deref().unwrap()).unwrap()
        };
        let s = apply(&mut conn, &[change(1, "expenses", &e.id, "insert", snapshot)]).unwrap();
        assert_eq!((s.updated, s.skipped_older), (0, 1));
    }

    #[test]
    fn delete_removes_the_row_and_a_missing_row_is_skipped() {
        let mut conn = db();
        apply(&mut conn, &[change(1, "waiters", "w-del", "insert", waiter_payload("w-del", "Gone Soon", "2026-12-08 09:00:00"))]).unwrap();
        let s = apply(&mut conn, &[
            change(2, "waiters", "w-del", "delete", json!({"deleted_at": "2026-12-08 10:00:00"})),
            change(3, "waiters", "never-existed", "delete", json!({})),
        ]).unwrap();
        assert_eq!((s.deleted, s.skipped_missing), (1, 1));
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM waiters WHERE id = 'w-del'", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 0);
    }

    #[test]
    fn malformed_changes_are_refused_with_the_change_named() {
        let mut conn = db();
        for (op, payload) in [
            ("insert", json!("not an object")),
            ("insert", json!({"full_name": "no updated_at"})),
            ("upsert", waiter_payload("w-1", "X", "2026-12-08 09:00:00")),
            ("insert", json!({"updated_at": "2026-12-08 09:00:00", "full_name": {"nested": 1}})),
        ] {
            let tx = conn.transaction().unwrap();
            let err = apply_changes(&tx, &[change(77, "waiters", "w-1", op, payload)]).unwrap_err().to_string();
            assert!(err.contains("change 77") && err.contains("waiters w-1"), "{err}");
        }
    }

    #[test]
    fn an_empty_list_does_nothing() {
        let mut conn = db();
        assert_eq!(apply(&mut conn, &[]).unwrap(), ApplySummary::default());
    }
}
