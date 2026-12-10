//! This device's pull cursor (P3-16): the server `seq` of the last change applied locally.
//!
//! Stored in `settings.sync_cursor` (migration 036), so it survives an app restart, travels with
//! every backup of the database and can be written inside the same SQLite transaction that
//! applies the pulled changes (P3-21 relies on that: cursor and data commit together or not at all).
//!
//! Rules:
//! - `0` means "nothing pulled yet".
//! - The cursor only moves FORWARD (`advance`): a late, repeated or out-of-order page can never
//!   make the device fetch old changes again or, worse, skip new ones.
//! - `reset` is the one way back to 0 (joining another restaurant / re-initial pull, P3-28).
//! - Per-device: never queued, never synced (`record.rs` drops every `sync_*` column).

use rusqlite::Connection;

use crate::errors::{AppError, AppResult};

/// The cursor to pass to `pull_changes(since, ...)`. `0` before the first pull.
pub fn read(conn: &Connection) -> AppResult<i64> {
    Ok(conn.query_row("SELECT sync_cursor FROM settings WHERE id = 1", [], |row| row.get(0))?)
}

/// Move the cursor forward to `to` (a page's `next_cursor`). Returns the cursor now stored.
/// A value at or below the stored one changes nothing; a negative value is refused.
/// Does not touch `updated_at` and queues nothing (per-device column).
pub fn advance(conn: &Connection, to: i64) -> AppResult<i64> {
    if to < 0 {
        return Err(AppError::Validation("the sync cursor cannot be negative".into()));
    }
    conn.execute("UPDATE settings SET sync_cursor = ?1 WHERE id = 1 AND sync_cursor < ?1", [to])?;
    read(conn)
}

/// Back to 0: the next pull fetches everything again. Only for joining a different restaurant
/// or an explicit full re-pull; never part of a normal cycle.
pub fn reset(conn: &Connection) -> AppResult<()> {
    conn.execute("UPDATE settings SET sync_cursor = 0 WHERE id = 1", [])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::migrations;

    fn conn() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        migrations::run(&conn).unwrap();
        conn
    }

    #[test]
    fn a_new_device_starts_at_zero() {
        assert_eq!(read(&conn()).unwrap(), 0);
    }

    #[test]
    fn advance_stores_the_value_and_returns_it() {
        let c = conn();
        assert_eq!(advance(&c, 42).unwrap(), 42);
        assert_eq!(read(&c).unwrap(), 42);
    }

    #[test]
    fn advance_never_moves_backwards() {
        let c = conn();
        advance(&c, 50).unwrap();
        assert_eq!(advance(&c, 10).unwrap(), 50, "an older page must not rewind the cursor");
        assert_eq!(advance(&c, 50).unwrap(), 50);
        assert_eq!(advance(&c, 51).unwrap(), 51);
    }

    #[test]
    fn a_negative_cursor_is_refused_and_changes_nothing() {
        let c = conn();
        advance(&c, 7).unwrap();
        assert!(advance(&c, -1).is_err());
        assert_eq!(read(&c).unwrap(), 7);
    }

    #[test]
    fn reset_goes_back_to_zero() {
        let c = conn();
        advance(&c, 99).unwrap();
        reset(&c).unwrap();
        assert_eq!(read(&c).unwrap(), 0);
    }

    #[test]
    fn the_cursor_survives_a_restart() {
        // "Restart" = close the database and open the same file again.
        let dir = std::env::temp_dir().join(format!("natra-cursor-{}", crate::ids::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("natra.db");
        {
            let c = Connection::open(&path).unwrap();
            migrations::run(&c).unwrap();
            advance(&c, 1234).unwrap();
        }
        {
            let c = Connection::open(&path).unwrap();
            migrations::run(&c).unwrap(); // startup runs migrations again: must not reset anything
            assert_eq!(read(&c).unwrap(), 1234);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn moving_the_cursor_does_not_touch_updated_at_or_queue_anything() {
        let c = conn();
        let before: String =
            c.query_row("SELECT updated_at FROM settings WHERE id = 1", [], |r| r.get(0)).unwrap();
        let queued_before: i64 = c.query_row("SELECT COUNT(*) FROM sync_queue", [], |r| r.get(0)).unwrap();
        advance(&c, 5).unwrap();
        let after: String =
            c.query_row("SELECT updated_at FROM settings WHERE id = 1", [], |r| r.get(0)).unwrap();
        let queued_after: i64 = c.query_row("SELECT COUNT(*) FROM sync_queue", [], |r| r.get(0)).unwrap();
        assert_eq!(before, after);
        assert_eq!(queued_before, queued_after);
    }

    #[test]
    fn the_database_itself_refuses_a_negative_cursor() {
        let c = conn();
        assert!(c.execute("UPDATE settings SET sync_cursor = -3 WHERE id = 1", []).is_err());
    }
}
