//! The local outbox (`sync_queue`, see `migrations/005_sync.sql`, rebuilt by 033).
//!
//! Every local write to a syncable table is meant to land a row here —
//! that's the hook point services will call into as they're wired up
//! for sync (see `sync::SYNCABLE_TABLES`). This module doesn't care who
//! writes to the queue, only how entries are read back out and marked
//! as they move through push: pending -> synced, or pending -> pending
//! (retried) -> failed once too many attempts have been burned.

use rusqlite::{Connection, Row};
use serde::{Deserialize, Serialize};

use crate::database::schema::sync_operation as op;
use crate::database::schema::sync_status as status;
use crate::errors::{AppError, AppResult};

/// A single outbox entry, as read back from `sync_queue`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueueEntry {
    pub id: i64,
    pub table_name: String,
    /// UUID of the affected row.
    pub record_id: String,
    pub operation: Operation,
    /// JSON snapshot of the row at write time (see `sync::record`).
    pub payload: Option<String>,
    pub status: String,
    pub attempts: i64,
    pub last_error: Option<String>,
    pub created_at: String,
    pub synced_at: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Operation {
    Insert,
    Update,
    Delete,
}

impl Operation {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Operation::Insert => op::INSERT,
            Operation::Update => op::UPDATE,
            Operation::Delete => op::DELETE,
        }
    }

    /// Parse the stored text. An unknown value (a damaged or hand-edited
    /// database; the CHECK constraint should prevent it) is an error the
    /// caller can report, never a panic inside the sync loop.
    fn from_str(s: &str) -> AppResult<Self> {
        match s {
            v if v == op::INSERT => Ok(Operation::Insert),
            v if v == op::UPDATE => Ok(Operation::Update),
            v if v == op::DELETE => Ok(Operation::Delete),
            other => Err(AppError::Internal(format!(
                "sync_queue.operation has an unknown value {other:?} (expected insert, update or delete)"
            ))),
        }
    }
}

/// A queue entry is retried this many times before it's parked as
/// `failed` and left for manual inspection (surfaced later via a
/// settings/sync-status screen) instead of retried forever.
const MAX_ATTEMPTS: i64 = 5;

impl QueueEntry {
    fn from_row(row: &Row) -> rusqlite::Result<Self> {
        let operation: String = row.get("operation")?;
        Ok(QueueEntry {
            id: row.get("id")?,
            table_name: row.get("table_name")?,
            record_id: row.get("record_id")?,
            operation: Operation::from_str(&operation).map_err(|e| {
                rusqlite::Error::FromSqlConversionFailure(
                    3,
                    rusqlite::types::Type::Text,
                    Box::new(std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string())),
                )
            })?,
            payload: row.get("payload")?,
            status: row.get("status")?,
            attempts: row.get("attempts")?,
            last_error: row.get("last_error")?,
            created_at: row.get("created_at")?,
            synced_at: row.get("synced_at")?,
        })
    }
}

/// Queue a local mutation for the next sync push. `payload` should be a
/// JSON object snapshot of the row (column name -> value). Services
/// should call `sync::record_change`, which builds it, instead.
pub fn enqueue(
    conn: &Connection,
    table_name: &str,
    record_id: &str,
    operation: Operation,
    payload: Option<&serde_json::Value>,
) -> AppResult<()> {
    let payload_json = payload.map(|v| v.to_string());
    conn.execute(
        "INSERT INTO sync_queue (table_name, record_id, operation, payload, status)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        rusqlite::params![table_name, record_id, operation.as_str(), payload_json, status::PENDING],
    )?;
    Ok(())
}

/// Oldest-first batch of entries still waiting to be pushed.
pub fn pending(conn: &Connection, limit: i64) -> AppResult<Vec<QueueEntry>> {
    let mut stmt = conn.prepare(
        "SELECT id, table_name, record_id, operation, payload, status, attempts, last_error, created_at, synced_at
         FROM sync_queue WHERE status = ?1 ORDER BY id ASC LIMIT ?2",
    )?;
    let rows = stmt
        .query_map(rusqlite::params![status::PENDING, limit], QueueEntry::from_row)?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// Mark an entry as successfully pushed.
pub fn mark_synced(conn: &Connection, id: i64) -> AppResult<()> {
    conn.execute(
        "UPDATE sync_queue SET status = ?1, synced_at = datetime('now'), last_error = NULL WHERE id = ?2",
        rusqlite::params![status::SYNCED, id],
    )?;
    Ok(())
}

/// Record a failed push attempt. Stays `pending` (so the next sync
/// cycle retries it) until `MAX_ATTEMPTS` is reached, then flips to
/// `failed` so a broken row can't spin forever without anyone noticing.
pub fn mark_failed(conn: &Connection, id: i64, error: &str) -> AppResult<()> {
    let attempts: i64 = conn.query_row(
        "SELECT attempts FROM sync_queue WHERE id = ?1",
        [id],
        |row| row.get(0),
    )?;
    let attempts = attempts + 1;
    let next_status = if attempts >= MAX_ATTEMPTS { status::FAILED } else { status::PENDING };

    conn.execute(
        "UPDATE sync_queue SET attempts = ?1, last_error = ?2, status = ?3 WHERE id = ?4",
        rusqlite::params![attempts, error, next_status, id],
    )?;
    Ok(())
}

/// Park an entry at once (status `failed`) without waiting for `MAX_ATTEMPTS`: used for refusals
/// that retrying can never fix (see `sync::problems`). Keeps `attempts` and `last_error`.
pub fn park(conn: &Connection, id: i64) -> AppResult<()> {
    conn.execute(
        "UPDATE sync_queue SET status = ?1 WHERE id = ?2 AND status = ?3",
        rusqlite::params![status::FAILED, id, status::PENDING],
    )?;
    Ok(())
}

/// Give every parked (`failed`) entry a fresh start: back to `pending` with `attempts` 0. The old
/// `last_error` stays until the next result replaces it. Returns how many were reset. Used by the
/// "Try again" button after the cause was fixed.
pub fn requeue_failed(conn: &Connection) -> AppResult<usize> {
    let n = conn.execute(
        "UPDATE sync_queue SET status = ?1, attempts = 0 WHERE status = ?2",
        rusqlite::params![status::PENDING, status::FAILED],
    )?;
    Ok(n)
}

/// Counts by status, used for a sync-status readout in the UI
/// (pending backlog size, and whether anything needs manual attention).
pub fn counts(conn: &Connection) -> AppResult<QueueCounts> {
    let mut count_for = |s: &str| -> AppResult<i64> {
        Ok(conn.query_row(
            "SELECT COUNT(*) FROM sync_queue WHERE status = ?1",
            [s],
            |row| row.get(0),
        )?)
    };
    Ok(QueueCounts {
        pending: count_for(status::PENDING)?,
        synced: count_for(status::SYNCED)?,
        failed: count_for(status::FAILED)?,
    })
}

#[derive(Debug, Clone, Serialize)]
pub struct QueueCounts {
    pub pending: i64,
    pub synced: i64,
    pub failed: i64,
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
    fn enqueue_then_read_pending() {
        let conn = db();
        let payload = serde_json::json!({"id": 1, "full_name": "Alex"});
        enqueue(&conn, "waiters", "w1", Operation::Insert, Some(&payload)).unwrap();

        let entries = pending(&conn, 10).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].table_name, "waiters");
        assert_eq!(entries[0].operation, Operation::Insert);
        assert!(entries[0].payload.as_deref().unwrap().contains("Alex"));
    }

    #[test]
    fn mark_synced_removes_entry_from_pending() {
        let conn = db();
        enqueue(&conn, "waiters", "w1", Operation::Insert, None).unwrap();
        let id = pending(&conn, 10).unwrap()[0].id;

        mark_synced(&conn, id).unwrap();

        assert!(pending(&conn, 10).unwrap().is_empty());
        assert_eq!(counts(&conn).unwrap().synced, 1);
    }

    #[test]
    fn mark_failed_retries_until_max_attempts_then_parks() {
        let conn = db();
        enqueue(&conn, "waiters", "w1", Operation::Update, None).unwrap();
        let id = pending(&conn, 10).unwrap()[0].id;

        for _ in 0..MAX_ATTEMPTS - 1 {
            mark_failed(&conn, id, "network blip").unwrap();
            // Still pending — eligible for the next retry.
            assert_eq!(pending(&conn, 10).unwrap().len(), 1);
        }

        mark_failed(&conn, id, "still failing").unwrap();
        assert!(pending(&conn, 10).unwrap().is_empty());
        assert_eq!(counts(&conn).unwrap().failed, 1);
    }

    #[test]
    fn delete_entries_carry_no_payload() {
        let conn = db();
        enqueue(&conn, "items", "i7", Operation::Delete, None).unwrap();
        let entry = &pending(&conn, 10).unwrap()[0];
        assert_eq!(entry.operation, Operation::Delete);
        assert!(entry.payload.is_none());
    }

    #[test]
    fn record_id_round_trips_a_uuid_and_rejects_blank() {
        let conn = db();
        let id = crate::ids::new_id();
        enqueue(&conn, "sales", &id, Operation::Insert, None).unwrap();
        assert_eq!(pending(&conn, 10).unwrap()[0].record_id, id);
        assert!(enqueue(&conn, "sales", "", Operation::Insert, None).is_err());
    }

    #[test]
    fn unknown_operation_text_is_an_error_not_a_panic() {
        assert_eq!(Operation::from_str("insert").unwrap(), Operation::Insert);
        assert_eq!(Operation::from_str("update").unwrap(), Operation::Update);
        assert_eq!(Operation::from_str("delete").unwrap(), Operation::Delete);
        for bad in ["", "upsert", "INSERT", "bogus"] {
            match Operation::from_str(bad) {
                Err(AppError::Internal(msg)) => assert!(msg.contains("unknown value"), "{msg}"),
                other => panic!("expected an error for {bad:?}, got {other:?}"),
            }
        }
    }

    #[test]
    fn a_bad_stored_operation_fails_the_read_with_an_error() {
        // The real table's CHECK refuses a bad value, so use a plain copy.
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE sync_queue (id INTEGER PRIMARY KEY, table_name TEXT, record_id TEXT, operation TEXT,
               payload TEXT, status TEXT, attempts INTEGER, last_error TEXT, created_at TEXT, synced_at TEXT);
             INSERT INTO sync_queue VALUES (1, 'items', 'a', 'bogus', NULL, 'pending', 0, NULL, 'now', NULL);",
        )
        .unwrap();
        let result = pending(&conn, 10);
        assert!(result.is_err(), "a damaged row must surface as an error");
        let msg = result.unwrap_err().to_string();
        assert!(msg.contains("unknown value"), "{msg}");
    }
}
