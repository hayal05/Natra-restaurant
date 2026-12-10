//! Database connection management.
//!
//! The app uses a single local SQLite file as the source of truth.
//! `Db` wraps a `rusqlite::Connection` behind a `Mutex` so it can be
//! shared as Tauri managed state across command handlers.

use crate::errors::AppResult;
use rusqlite::Connection;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};

pub struct Db(pub Mutex<Connection>);

/// How long a statement waits for another connection or program (a backup tool, an
/// antivirus scanner) to let go of the data file before it fails with `DatabaseBusy`.
/// rusqlite already defaults to 5 s; it is set explicitly so the behaviour is written
/// down and tested (P5-09).
pub const BUSY_TIMEOUT_MS: u64 = 5_000;

impl Db {
    /// Open (or create) the local SQLite database at `path`, apply
    /// pragmas, and run any pending migrations.
    pub fn init(path: &Path) -> AppResult<Self> {
        let conn = Connection::open(path)?;
        conn.busy_timeout(std::time::Duration::from_millis(BUSY_TIMEOUT_MS))?;

        // Enforce foreign keys — SQLite has them off by default per-connection.
        conn.execute_batch("PRAGMA foreign_keys = ON; PRAGMA journal_mode = WAL;")?;

        // An older build must never run on data a newer build already changed (P5-18).
        crate::database::migrations::refuse_newer_database(&conn, crate::database::migrations::MIGRATIONS)?;

        // Keep a safety copy of an existing database before it is migrated.
        crate::database::pre_migration::backup_if_needed(&conn, path)?;
        crate::database::migrations::run(&conn)?;
        // First run only: give this installation its permanent device id.
        crate::services::settings_service::ensure_device_id(&conn)?;
        // Installations set up before restaurant ids existed get one now.
        crate::services::settings_service::backfill_restaurant_id(&conn)?;

        Ok(Db(Mutex::new(conn)))
    }

    /// Open an in-memory database (used in tests) with migrations applied.
    #[allow(dead_code)]
    pub fn init_in_memory() -> AppResult<Self> {
        let conn = Connection::open_in_memory()?;
        conn.execute_batch("PRAGMA foreign_keys = ON;")?;
        crate::database::migrations::run(&conn)?;
        crate::services::settings_service::ensure_device_id(&conn)?;
        Ok(Db(Mutex::new(conn)))
    }

    /// Acquire the connection lock. Every command handler goes through
    /// this instead of `self.0.lock().unwrap()` directly, because a
    /// bare `.unwrap()` there is a correctness bug, not just a style
    /// nit: `rusqlite::Connection` operations never panic (they return
    /// `Result`), so the only way this mutex can be poisoned is a
    /// panic somewhere else entirely unrelated to the data underneath
    /// it — a bug in one command's logic, an out-of-bounds index, a
    /// bad `expect()`. `.unwrap()`-ing a poisoned mutex there would
    /// turn that one bug into a permanently bricked app: every command
    /// after it panics too, forever, until the process restarts.
    ///
    /// The connection itself is fine even after a poisoning panic —
    /// nothing about *using* it can corrupt its internal state — so we
    /// recover the guard and keep going, logging so the underlying
    /// panic doesn't go unnoticed.
    pub fn lock(&self) -> MutexGuard<'_, Connection> {
        match self.0.lock() {
            Ok(guard) => guard,
            Err(poisoned) => {
                eprintln!(
                    "[db] mutex was poisoned by a panic elsewhere in the app; \
                     recovering the connection so the app keeps working"
                );
                poisoned.into_inner()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// P1-51 tooling: run the REAL startup path (pre-migration backup + all
    /// migrations + id backfills) on a database file you name. Not part of the
    /// normal suite (`#[ignore]`):
    ///   NATRA_MIGRATE_DB=/path/copy.db cargo test migrate_external_db -- --ignored --nocapture
    /// Always point it at a COPY. Then compare with scripts/fingerprint.py.
    #[test]
    #[ignore]
    fn migrate_external_db() {
        let path = std::env::var("NATRA_MIGRATE_DB")
            .expect("set NATRA_MIGRATE_DB to the path of a COPY of the database");
        let db = Db::init(std::path::Path::new(&path)).expect("migrations failed");
        let conn = db.lock();
        let n: i64 = conn
            .query_row("SELECT count(*) FROM schema_migrations", [], |r| r.get(0))
            .unwrap();
        println!("migrations applied in total: {n}");
        // Fold the WAL into the main file so read-only tools see everything.
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);").unwrap();
    }

    #[test]
    fn the_busy_timeout_is_set_and_a_second_program_holding_the_file_gives_a_plain_error() {
        let dir = std::env::temp_dir().join(format!("natra-busy-{}", crate::ids::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("natra.db");
        let db = Db::init(&path).unwrap();
        {
            let conn = db.lock();
            let ms: i64 = conn.query_row("PRAGMA busy_timeout", [], |r| r.get(0)).unwrap();
            assert_eq!(ms as u64, BUSY_TIMEOUT_MS);
            // Fold the WAL so a second connection starts from a clean file.
            conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);").unwrap();
        }

        // Another program takes the write lock and keeps it.
        let other = Connection::open(&path).unwrap();
        other.execute_batch("BEGIN IMMEDIATE;").unwrap();

        // The app's connection waits, then fails with the readable error (short wait here).
        let conn = db.lock();
        conn.busy_timeout(std::time::Duration::from_millis(50)).unwrap();
        let err: crate::errors::AppError = conn
            .execute("UPDATE settings SET updated_at = updated_at", [])
            .unwrap_err()
            .into();
        assert!(matches!(err, crate::errors::AppError::DatabaseBusy), "{err:?}");
        drop(conn);

        // The app is still usable once the other program is done: no restart needed.
        other.execute_batch("COMMIT;").unwrap();
        let conn = db.lock();
        conn.execute("UPDATE settings SET updated_at = updated_at", []).unwrap();
        drop(conn);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn lock_recovers_after_a_panic_poisons_the_mutex() {
        let db = Db::init_in_memory().unwrap();

        // Poison the mutex the same way a bug in some unrelated command
        // would: panic while holding the guard.
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _conn = db.lock();
            panic!("simulated bug in a command handler");
        }));
        assert!(result.is_err());

        // A naive `self.0.lock().unwrap()` would panic here too. `lock()`
        // must not — the app has to keep serving other commands.
        let conn = db.lock();
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM settings", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 1);
    }

    #[test]
    fn device_id_is_created_on_first_run_and_survives_restart() {
        let dir = std::env::temp_dir().join(format!("natra-test-{}", crate::ids::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("natra.db");

        let first = {
            let db = Db::init(&path).unwrap();
            let conn = db.lock();
            let id = crate::services::settings_service::get_settings(&conn).unwrap().device_id;
            drop(conn);
            id
        };
        let first = first.expect("device_id generated on first run");
        assert_eq!(first.len(), 36);

        // "Restart": open the same file again.
        let second = {
            let db = Db::init(&path).unwrap();
            let conn = db.lock();
            let id = crate::services::settings_service::get_settings(&conn).unwrap().device_id;
            drop(conn);
            id
        };
        assert_eq!(second.as_deref(), Some(first.as_str()));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
