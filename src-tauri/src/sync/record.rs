//! `record_change`: snapshot a synced row into the outbox (P1-75).

use rusqlite::{types::ValueRef, Transaction};
use serde_json::{Map, Value};

use crate::errors::{AppError, AppResult};
use crate::sync::queue::{self, Operation};

/// Tables whose rows are synced. Table names reach SQL only from this list.
pub const SYNCABLE_TABLES: &[&str] = &[
    "waiters", "categories", "items", "raw_materials", "raw_material_purchases",
    "raw_material_month_closings", "raw_material_month_closing_lines",
    "raw_material_closing_audit", "expenses", "sales", "sale_items", "users", "settings",
];

/// Columns that stay on this device.
///
/// `users`: the lockout counters belong to this machine's login screen.
/// `settings` is one row per restaurant, but some of its columns describe
/// THIS device: the sync switch and its connection fields (every `sync_*` column), the device's own id, and
/// the backup switch. Sending them would make a pulled settings row overwrite
/// another device's identity, so they never enter a payload.
pub(crate) fn is_local_only(table: &str, column: &str) -> bool {
    column == "legacy_id"
        || (table == "users" && matches!(column, "failed_login_attempts" | "locked_until"))
        || (table == "settings"
            && (matches!(column, "device_id" | "backup_enabled") || column.starts_with("sync_")))
}

/// Queue the row `table`/`id` as it is now, inside the caller's transaction,
/// so the change and its outbox entry commit or roll back together. Call it
/// AFTER the write. Soft deletes keep the row, so they carry a payload too.
pub fn record_change(tx: &Transaction, table: &str, id: &str, op: Operation) -> AppResult<()> {
    if !SYNCABLE_TABLES.contains(&table) {
        return Err(AppError::Sync(format!("table {table} is not synced")));
    }
    let mut stmt = tx.prepare(&format!("SELECT * FROM {table} WHERE id = ?1"))?;
    let columns: Vec<String> = stmt.column_names().iter().map(|c| c.to_string()).collect();
    let mut rows = stmt.query([id])?;
    let row = rows
        .next()?
        .ok_or_else(|| AppError::NotFound(format!("{table} {id}")))?;

    let mut snapshot = Map::new();
    for (i, column) in columns.iter().enumerate() {
        if is_local_only(table, column) {
            continue;
        }
        let value = match row.get_ref(i)? {
            ValueRef::Null => Value::Null,
            ValueRef::Integer(n) => Value::from(n),
            ValueRef::Real(x) => Value::from(x),
            ValueRef::Text(t) => Value::from(String::from_utf8_lossy(t).into_owned()),
            ValueRef::Blob(_) => {
                return Err(AppError::Sync(format!("{table}.{column} is binary")))
            }
        };
        snapshot.insert(column.clone(), value);
    }
    queue::enqueue(tx, table, id, op, Some(&Value::Object(snapshot)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::migrations;
    use crate::services::waiter_service;
    use rusqlite::Connection;

    fn db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        migrations::run(&conn).unwrap();
        conn
    }

    #[test]
    fn snapshots_the_row_and_rolls_back_with_its_transaction() {
        let mut conn = db();
        let waiter = waiter_service::create_waiter(&conn, "Alex", None, None).unwrap();
        let before = queue::pending(&conn, 100).unwrap().len();

        let tx = conn.transaction().unwrap();
        record_change(&tx, "waiters", &waiter.id, Operation::Insert).unwrap();
        drop(tx); // rollback
        assert_eq!(queue::pending(&conn, 100).unwrap().len(), before);

        let tx = conn.transaction().unwrap();
        record_change(&tx, "waiters", &waiter.id, Operation::Insert).unwrap();
        tx.commit().unwrap();
        let entry = queue::pending(&conn, 100).unwrap().pop().unwrap();
        let json: Value = serde_json::from_str(entry.payload.as_deref().unwrap()).unwrap();
        assert_eq!(entry.record_id, waiter.id);
        assert_eq!(json["full_name"], "Alex");
        assert_eq!(json["phone"], Value::Null);
    }

    #[test]
    fn local_only_columns_are_left_out() {
        let mut conn = db();
        let tx = conn.transaction().unwrap();
        record_change(&tx, "settings", "1", Operation::Update).unwrap();
        let payload = queue::pending(&tx, 1).unwrap()[0].payload.clone().unwrap();
        assert!(payload.contains("restaurant_name"));
        assert!(!payload.contains("sync_enabled"));
    }

    fn payload_of(conn: &Connection, table: &str, id: &str) -> Value {
        let tx = conn.unchecked_transaction().unwrap();
        record_change(&tx, table, id, Operation::Update).unwrap();
        let entry = queue::pending(&tx, 100).unwrap().pop().unwrap();
        let json = serde_json::from_str(entry.payload.as_deref().unwrap()).unwrap();
        tx.commit().unwrap();
        json
    }

    #[test]
    fn users_payload_carries_the_hash_but_not_the_lockout_counters() {
        let mut conn = db();
        let admin = crate::services::auth_service::initialize_admin(&mut conn, "admin", "supersecret", "Owner").unwrap();
        conn.execute(
            "UPDATE users SET failed_login_attempts = 3, locked_until = '2030-01-01 00:00:00' WHERE id = ?1",
            [&admin.id],
        )
        .unwrap();
        let json = payload_of(&conn, "users", &admin.id);
        let obj = json.as_object().unwrap();
        for kept in ["id", "username", "password_hash", "full_name", "role", "is_active", "restaurant_id", "device_id", "deleted_at", "updated_at"] {
            assert!(obj.contains_key(kept), "users payload lacks {kept}");
        }
        for left_out in ["failed_login_attempts", "locked_until", "legacy_id"] {
            assert!(!obj.contains_key(left_out), "users payload must not carry {left_out}");
        }
        assert_eq!(json["username"], "admin");
    }

    #[test]
    fn settings_payload_keeps_shared_columns_and_drops_per_device_ones() {
        let conn = db();
        crate::services::settings_service::ensure_device_id(&conn).unwrap();
        crate::services::settings_service::enable_sync(&conn).unwrap();
        conn.execute("UPDATE settings SET sync_host = 'db.example.com', sync_port = 5432, sync_dbname = 'natra', sync_user = 'natra_app' WHERE id = 1", []).unwrap();
        let json = payload_of(&conn, "settings", "1");
        let obj = json.as_object().unwrap();
        for kept in ["id", "restaurant_name", "currency", "currency_scale", "restaurant_id", "is_initialized", "created_at", "updated_at"] {
            assert!(obj.contains_key(kept), "settings payload lacks {kept}");
        }
        for left_out in ["sync_enabled", "sync_host", "sync_port", "sync_dbname", "sync_user", "sync_cursor", "device_id", "backup_enabled"] {
            assert!(!obj.contains_key(left_out), "settings payload must not carry {left_out}");
        }
        assert!(!obj.keys().any(|k| k.starts_with("turso_") || k.starts_with("sync_")), "per-device columns leaked");
        assert!(!json.to_string().contains("db.example.com"));
    }

    #[test]
    fn unknown_tables_and_missing_rows_are_refused() {
        let mut conn = db();
        let tx = conn.transaction().unwrap();
        assert!(record_change(&tx, "sync_queue", "1", Operation::Update).is_err());
        assert!(record_change(&tx, "waiters", "nope", Operation::Update).is_err());
    }
}
