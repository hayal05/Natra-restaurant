//! Application settings: restaurant name/currency, and the optional cloud
//! sync configuration. Backed by the single-row `settings` table
//! (id is always 1 — enforced by a DB CHECK constraint).

use rusqlite::Connection;

use crate::errors::{AppError, AppResult};
use crate::models::Settings;
use crate::sync::{queue::Operation, record_change};

/// Read the (always-present) settings row.
pub fn get_settings(conn: &Connection) -> AppResult<Settings> {
    Ok(conn.query_row("SELECT * FROM settings WHERE id = 1", [], Settings::from_row)?)
}

/// Returns this installation's permanent `device_id`, generating and saving
/// a new UUIDv7 the first time (or if the stored value is blank). Safe to
/// call on every startup: an existing id is never changed.
pub fn ensure_device_id(conn: &Connection) -> AppResult<String> {
    let existing: Option<String> =
        conn.query_row("SELECT device_id FROM settings WHERE id = 1", [], |row| row.get(0))?;
    if let Some(id) = existing {
        if !id.trim().is_empty() {
            return Ok(id);
        }
    }
    conn.execute(
        "UPDATE settings SET device_id = ?1 WHERE id = 1 AND (device_id IS NULL OR trim(device_id) = '')",
        [crate::ids::new_id()],
    )?;
    Ok(conn.query_row("SELECT device_id FROM settings WHERE id = 1", [], |row| row.get(0))?)
}

/// Returns the restaurant id, generating and saving a UUIDv7 if there is none
/// yet (or it is blank). An existing id is never changed, which is what lets
/// a device that joined an existing restaurant keep that restaurant's id.
pub fn ensure_restaurant_id(conn: &Connection) -> AppResult<String> {
    let existing: Option<String> =
        conn.query_row("SELECT restaurant_id FROM settings WHERE id = 1", [], |row| row.get(0))?;
    if let Some(id) = existing {
        if !id.trim().is_empty() {
            return Ok(id);
        }
    }
    conn.execute(
        "UPDATE settings SET restaurant_id = ?1 WHERE id = 1 AND (restaurant_id IS NULL OR trim(restaurant_id) = '')",
        [crate::ids::new_id()],
    )?;
    Ok(conn.query_row("SELECT restaurant_id FROM settings WHERE id = 1", [], |row| row.get(0))?)
}

/// Called when this device *joins* an existing restaurant (sync phase): stores
/// the restaurant id received from the cloud instead of a locally generated one.
///
/// Rules: the id must be a valid UUID (stored lowercase, hyphenated); if this
/// database already has a different restaurant id it is refused, because every
/// row already carries the old id; re-adopting the same id is a no-op.
pub fn adopt_restaurant_id(conn: &Connection, restaurant_id: &str) -> AppResult<String> {
    let parsed = uuid::Uuid::parse_str(restaurant_id.trim())
        .map_err(|_| AppError::Validation("restaurant id must be a valid UUID".into()))?;
    let wanted = parsed.hyphenated().to_string();

    let existing: Option<String> =
        conn.query_row("SELECT restaurant_id FROM settings WHERE id = 1", [], |row| row.get(0))?;
    match existing.as_deref().map(str::trim) {
        Some(id) if !id.is_empty() => {
            if id == wanted {
                Ok(wanted)
            } else {
                Err(AppError::Validation(
                    "this database already belongs to a different restaurant".into(),
                ))
            }
        }
        _ => {
            conn.execute(
                "UPDATE settings SET restaurant_id = ?1, updated_at = datetime('now') WHERE id = 1",
                [&wanted],
            )?;
            Ok(wanted)
        }
    }
}

/// Startup step for installations created before `restaurant_id` existed:
/// if setup is already complete but there is no restaurant id, create one.
/// Does nothing on a database that has not been initialized yet (the id is
/// then created by `auth_service::initialize_admin`).
pub fn backfill_restaurant_id(conn: &Connection) -> AppResult<()> {
    let initialized: bool =
        conn.query_row("SELECT is_initialized FROM settings WHERE id = 1", [], |row| row.get(0))?;
    if initialized {
        ensure_restaurant_id(conn)?;
    }
    Ok(())
}

/// Update the general, user-facing settings (name shown in the app,
/// currency used for formatting). Does not touch sync configuration.
pub fn update_general(conn: &Connection, restaurant_name: &str, currency: &str) -> AppResult<Settings> {
    if restaurant_name.trim().is_empty() {
        return Err(AppError::Validation("restaurant name is required".into()));
    }
    if currency.trim().is_empty() {
        return Err(AppError::Validation("currency is required".into()));
    }

    // The row and its outbox entry commit together (P1-81).
    let tx = conn.unchecked_transaction()?;
    tx.execute(
        "UPDATE settings SET restaurant_name = ?1, currency = ?2, updated_at = datetime('now') WHERE id = 1",
        rusqlite::params![restaurant_name, currency],
    )?;
    record_change(&tx, "settings", "1", Operation::Update)?;
    tx.commit()?;
    get_settings(conn)
}

/// Switch cloud sync on for this device. Only the per-device switch changes, so
/// nothing is queued. Connection details (P3-05) and the password (credential
/// store) are saved by `save_sync_config`, which calls this once they are stored.
pub fn enable_sync(conn: &Connection) -> AppResult<Settings> {
    conn.execute(
        "UPDATE settings SET sync_enabled = 1, updated_at = datetime('now') WHERE id = 1",
        [],
    )?;
    get_settings(conn)
}

/// Switch cloud sync off for this device. The connection and its password are kept;
/// forgetting them is `sync::config::clear_and_disable` (command `clear_sync_config`).
pub fn disable_sync(conn: &Connection) -> AppResult<Settings> {
    conn.execute(
        "UPDATE settings SET sync_enabled = 0, updated_at = datetime('now') WHERE id = 1",
        [],
    )?;
    get_settings(conn)
}

/// Toggle the daily Excel backup on/off (see `crate::backup`). Per-device, so
/// nothing is queued. On by
/// default — the background loop checks this every tick, so flipping
/// it here takes effect on the next tick without a restart, same as
/// sync.
pub fn set_backup_enabled(conn: &Connection, enabled: bool) -> AppResult<Settings> {
    conn.execute(
        "UPDATE settings SET backup_enabled = ?1, updated_at = datetime('now') WHERE id = 1",
        rusqlite::params![enabled],
    )?;
    get_settings(conn)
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
    fn defaults_are_seeded_on_migration() {
        let conn = db();
        let settings = get_settings(&conn).unwrap();
        assert_eq!(settings.restaurant_name, "My Restaurant");
        assert_eq!(settings.currency, "USD");
        assert_eq!(settings.currency_scale, 100);
        assert!(settings.device_id.is_none(), "device_id is generated at startup, not by SQL");
        assert!(settings.restaurant_id.is_none(), "restaurant_id is generated at first-run setup");
        assert!(!settings.is_initialized);
        assert!(!settings.sync_enabled);
        assert!(settings.backup_enabled);
    }

    #[test]
    fn ensure_device_id_generates_once_and_keeps_it() {
        let conn = db();
        let first = ensure_device_id(&conn).unwrap();
        assert_eq!(first.len(), 36);
        assert_eq!(ensure_device_id(&conn).unwrap(), first);
        assert_eq!(get_settings(&conn).unwrap().device_id.as_deref(), Some(first.as_str()));
    }

    #[test]
    fn ensure_device_id_never_overwrites_an_existing_value() {
        let conn = db();
        conn.execute("UPDATE settings SET device_id = 'existing-device' WHERE id = 1", []).unwrap();
        assert_eq!(ensure_device_id(&conn).unwrap(), "existing-device");
    }

    #[test]
    fn ensure_device_id_replaces_a_blank_value() {
        let conn = db();
        conn.execute("UPDATE settings SET device_id = '  ' WHERE id = 1", []).unwrap();
        let id = ensure_device_id(&conn).unwrap();
        assert_eq!(id.len(), 36);
    }

    #[test]
    fn ensure_restaurant_id_generates_once_and_keeps_it() {
        let conn = db();
        let first = ensure_restaurant_id(&conn).unwrap();
        assert_eq!(first.len(), 36);
        assert_eq!(ensure_restaurant_id(&conn).unwrap(), first);
        assert_eq!(get_settings(&conn).unwrap().restaurant_id.as_deref(), Some(first.as_str()));
    }

    #[test]
    fn restaurant_id_and_device_id_are_different_values() {
        let conn = db();
        assert_ne!(ensure_restaurant_id(&conn).unwrap(), ensure_device_id(&conn).unwrap());
    }

    #[test]
    fn backfill_skips_uninitialized_and_fills_initialized_databases() {
        let conn = db();
        backfill_restaurant_id(&conn).unwrap();
        assert!(get_settings(&conn).unwrap().restaurant_id.is_none());

        conn.execute("UPDATE settings SET is_initialized = 1 WHERE id = 1", []).unwrap();
        backfill_restaurant_id(&conn).unwrap();
        let id = get_settings(&conn).unwrap().restaurant_id.expect("backfilled");
        backfill_restaurant_id(&conn).unwrap();
        assert_eq!(get_settings(&conn).unwrap().restaurant_id, Some(id));
    }

    #[test]
    fn update_general_does_not_change_device_id() {
        let conn = db();
        let id = ensure_device_id(&conn).unwrap();
        update_general(&conn, "NATRA Grill", "ETB").unwrap();
        assert_eq!(get_settings(&conn).unwrap().device_id, Some(id));
    }

    #[test]
    fn currency_scale_only_accepts_supported_values() {
        let conn = db();
        for ok in [1, 10, 100, 1000] {
            conn.execute("UPDATE settings SET currency_scale = ?1 WHERE id = 1", [ok]).unwrap();
        }
        for bad in [0, -100, 7, 10_000] {
            assert!(conn.execute("UPDATE settings SET currency_scale = ?1 WHERE id = 1", [bad]).is_err());
        }
    }

    #[test]
    fn update_general_keeps_currency_scale() {
        let conn = db();
        let updated = update_general(&conn, "NATRA Grill", "ETB").unwrap();
        assert_eq!(updated.currency_scale, crate::money::DEFAULT_SCALE);
    }

    #[test]
    fn backup_enabled_toggles() {
        let conn = db();
        let disabled = set_backup_enabled(&conn, false).unwrap();
        assert!(!disabled.backup_enabled);

        let enabled = set_backup_enabled(&conn, true).unwrap();
        assert!(enabled.backup_enabled);
    }

    #[test]
    fn update_general_persists_changes() {
        let conn = db();
        let updated = update_general(&conn, "NATRA Grill", "ETB").unwrap();
        assert_eq!(updated.restaurant_name, "NATRA Grill");
        assert_eq!(updated.currency, "ETB");
    }

    #[test]
    fn empty_restaurant_name_is_rejected() {
        let conn = db();
        let result = update_general(&conn, "  ", "USD");
        assert!(matches!(result, Err(AppError::Validation(_))));
    }

    #[test]
    fn enable_then_disable_sync_round_trips() {
        let conn = db();
        let enabled = enable_sync(&conn).unwrap();
        assert!(enabled.sync_enabled);

        let disabled = disable_sync(&conn).unwrap();
        assert!(!disabled.sync_enabled);
    }

    #[test]
    fn settings_table_has_no_turso_columns() {
        let conn = db();
        let mut stmt = conn.prepare("SELECT name FROM pragma_table_info('settings')").unwrap();
        let columns: Vec<String> = stmt.query_map([], |r| r.get(0)).unwrap().map(|r| r.unwrap()).collect();
        assert!(!columns.iter().any(|c| c.starts_with("turso_")), "{columns:?}");
        for kept in ["sync_enabled", "backup_enabled", "device_id", "restaurant_id", "currency_scale"] {
            assert!(columns.iter().any(|c| c == kept), "settings lost {kept}");
        }
    }

    #[test]
    fn disabling_sync_keeps_the_rest_of_the_row() {
        let conn = db();
        update_general(&conn, "NATRA Grill", "ETB").unwrap();
        enable_sync(&conn).unwrap();
        let off = disable_sync(&conn).unwrap();
        assert!(!off.sync_enabled);
        assert_eq!(off.restaurant_name, "NATRA Grill");
    }
    #[test]
    fn adopt_restaurant_id_sets_it_on_a_fresh_database() {
        let conn = db();
        let id = crate::ids::new_id();
        assert_eq!(adopt_restaurant_id(&conn, &id.to_uppercase()).unwrap(), id);
        assert_eq!(get_settings(&conn).unwrap().restaurant_id, Some(id.clone()));
        // ensure_* keeps the adopted id instead of generating its own
        assert_eq!(ensure_restaurant_id(&conn).unwrap(), id);
    }

    #[test]
    fn adopt_restaurant_id_is_idempotent_but_never_replaces_a_different_id() {
        let conn = db();
        let own = ensure_restaurant_id(&conn).unwrap();
        assert_eq!(adopt_restaurant_id(&conn, &own).unwrap(), own);
        let err = adopt_restaurant_id(&conn, &crate::ids::new_id()).unwrap_err();
        assert!(matches!(err, AppError::Validation(_)));
        assert_eq!(get_settings(&conn).unwrap().restaurant_id, Some(own));
    }

    #[test]
    fn adopt_restaurant_id_rejects_garbage() {
        let conn = db();
        for bad in ["", "   ", "not-a-uuid", "123"] {
            assert!(matches!(adopt_restaurant_id(&conn, bad), Err(AppError::Validation(_))), "{bad:?}");
        }
        assert!(get_settings(&conn).unwrap().restaurant_id.is_none());
    }

    #[test]
    fn restaurant_id_survives_general_and_sync_updates() {
        let conn = db();
        let id = ensure_restaurant_id(&conn).unwrap();
        update_general(&conn, "NATRA Grill", "ETB").unwrap();
        enable_sync(&conn).unwrap();
        disable_sync(&conn).unwrap();
        set_backup_enabled(&conn, false).unwrap();
        assert_eq!(get_settings(&conn).unwrap().restaurant_id, Some(id));
    }

    fn queued(conn: &Connection) -> Vec<crate::sync::queue::QueueEntry> {
        crate::sync::queue::pending(conn, 100).unwrap()
    }

    #[test]
    fn update_general_queues_one_settings_row_with_the_new_values() {
        let conn = db();
        assert!(queued(&conn).is_empty());
        update_general(&conn, "NATRA Grill", "ETB").unwrap();
        let rows = queued(&conn);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].table_name, "settings");
        assert_eq!(rows[0].record_id, "1");
        assert_eq!(rows[0].operation, Operation::Update);
        let json: serde_json::Value = serde_json::from_str(rows[0].payload.as_deref().unwrap()).unwrap();
        assert_eq!(json["restaurant_name"], "NATRA Grill");
        assert_eq!(json["currency"], "ETB");
    }

    #[test]
    fn rejected_update_general_queues_nothing() {
        let conn = db();
        assert!(update_general(&conn, "  ", "USD").is_err());
        assert!(update_general(&conn, "Grill", "").is_err());
        assert!(queued(&conn).is_empty());
    }

    #[test]
    fn per_device_and_receive_side_writes_queue_nothing() {
        let conn = db();
        ensure_device_id(&conn).unwrap();
        enable_sync(&conn).unwrap();
        disable_sync(&conn).unwrap();
        set_backup_enabled(&conn, false).unwrap();
        adopt_restaurant_id(&conn, &crate::ids::new_id()).unwrap();
        assert!(queued(&conn).is_empty(), "these changes never leave the device");
    }

    #[test]
    fn settings_json_exposes_ids_and_no_credential_fields() {
        let conn = db();
        let id = ensure_restaurant_id(&conn).unwrap();
        enable_sync(&conn).unwrap();
        let json = serde_json::to_value(get_settings(&conn).unwrap()).unwrap();
        assert_eq!(json["restaurant_id"], id.as_str());
        for key in json.as_object().unwrap().keys() {
            assert!(!key.contains("token") && !key.contains("password") && !key.starts_with("turso"), "{key}");
        }
    }
}
