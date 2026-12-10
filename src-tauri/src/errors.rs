//! Central error type for the application.
//!
//! Every layer (database, services, commands) returns `AppResult<T>`.
//! Tauri commands convert this into a `String` at the boundary since
//! that's what the frontend receives as a rejected promise.

use serde::Serialize;
use thiserror::Error;

pub type AppResult<T> = Result<T, AppError>;

#[derive(Debug, Error)]
pub enum AppError {
    #[error("database error: {0}")]
    Database(rusqlite::Error),

    /// The local data file is locked by another connection or program (P5-09).
    /// The text is a contract with the screens: keep the `database busy:` prefix.
    #[error("database busy: the data file is in use by another program (a backup tool or an antivirus?). Wait a few seconds and try again. This action was not saved.")]
    DatabaseBusy,

    /// The disk (or the database size limit) is full (P5-09). Keep the `disk full:` prefix.
    #[error("disk full: this computer has no free space left, so this action was not saved. Free some space (delete old files or move backups to another drive) and try again.")]
    DiskFull,

    #[error("not found: {0}")]
    NotFound(String),

    #[error("validation error: {0}")]
    Validation(String),

    #[error("authentication error: {0}")]
    Auth(String),

    #[error("system not initialized")]
    NotInitialized,

    #[error("system already initialized")]
    AlreadyInitialized,

    #[error("sync error: {0}")]
    Sync(String),

    #[error("internal error: {0}")]
    Internal(String),
}

/// Every SQLite error enters the app through this one conversion (`?`), so the two
/// failures a person can fix themselves get their own plain error instead of the raw
/// driver text: a locked data file (SQLITE_BUSY / SQLITE_LOCKED, after the busy timeout
/// of `database::connection::BUSY_TIMEOUT_MS`) and a full disk (SQLITE_FULL). Everything
/// else stays `AppError::Database`. A statement that fails this way inside a transaction
/// leaves the transaction to be rolled back by its owner (dropping it), so nothing is
/// half-saved.
impl From<rusqlite::Error> for AppError {
    fn from(err: rusqlite::Error) -> Self {
        use rusqlite::ErrorCode;
        if let rusqlite::Error::SqliteFailure(f, _) = &err {
            match f.code {
                ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked => return AppError::DatabaseBusy,
                ErrorCode::DiskFull => return AppError::DiskFull,
                _ => {}
            }
        }
        AppError::Database(err)
    }
}

/// Errors from the PostgreSQL sync client (`sync::` transport) — collapsed to a
/// message string, same treatment as every other backend error once it crosses
/// into `AppError`. A server-side error keeps its own message (`as_db_error`),
/// because `to_string()` alone only says "db error".
impl From<tokio_postgres::Error> for AppError {
    fn from(err: tokio_postgres::Error) -> Self {
        match err.as_db_error() {
            Some(db) => AppError::Sync(format!("server error: {}", db.message())),
            None => AppError::Sync(err.to_string()),
        }
    }
}

/// Errors from writing the daily backup workbook (see `backup::export`)
/// — collapsed to a message string, same treatment as every other
/// backend error once it crosses into `AppError`.
impl From<rust_xlsxwriter::XlsxError> for AppError {
    fn from(err: rust_xlsxwriter::XlsxError) -> Self {
        AppError::Internal(format!("backup export failed: {err}"))
    }
}

/// Tauri commands must return values that implement `Serialize` for the
/// error case too, so the frontend gets a clean message instead of a
/// generic failure. We serialize AppError as a plain string.
impl Serialize for AppError {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(&self.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;
    use std::time::Duration;

    fn temp_dir() -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("natra-err-{}", crate::ids::new_id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn a_locked_data_file_becomes_database_busy_and_the_text_is_plain() {
        let dir = temp_dir();
        let path = dir.join("busy.db");
        let holder = Connection::open(&path).unwrap();
        holder.execute_batch("CREATE TABLE t (x INTEGER);").unwrap();
        // Another program holds the file exclusively.
        holder.execute_batch("BEGIN EXCLUSIVE;").unwrap();

        let other = Connection::open(&path).unwrap();
        other.busy_timeout(Duration::from_millis(50)).unwrap();
        let err: AppError = other.execute("INSERT INTO t VALUES (1)", []).unwrap_err().into();
        assert!(matches!(err, AppError::DatabaseBusy), "{err:?}");
        let text = err.to_string();
        assert!(text.starts_with("database busy:"), "{text}");
        assert!(text.contains("not saved"));
        assert!(!text.to_lowercase().contains("sqlite"));

        // When the other program lets go, the same action works.
        holder.execute_batch("COMMIT;").unwrap();
        other.execute("INSERT INTO t VALUES (1)", []).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_full_disk_becomes_disk_full_and_the_transaction_leaves_nothing_behind() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE t (x BLOB);").unwrap();
        conn.execute("INSERT INTO t VALUES (zeroblob(100))", []).unwrap();
        // Model the disk running out: the file may not grow past a few pages.
        conn.execute_batch("PRAGMA max_page_count = 8;").unwrap();

        let before: i64 = conn.query_row("SELECT count(*) FROM t", [], |r| r.get(0)).unwrap();
        let failure: AppError = {
            let tx = conn.transaction().unwrap();
            let mut hit = None;
            for _ in 0..200 {
                if let Err(e) = tx.execute("INSERT INTO t VALUES (zeroblob(4000))", []) {
                    hit = Some(AppError::from(e));
                    break;
                }
            }
            // Dropping the transaction without commit = rollback, like every service does on `?`.
            hit.expect("the page limit must be reached")
        };
        assert!(matches!(failure, AppError::DiskFull), "{failure:?}");
        let text = failure.to_string();
        assert!(text.starts_with("disk full:"), "{text}");
        assert!(text.contains("not saved"));

        let after: i64 = conn.query_row("SELECT count(*) FROM t", [], |r| r.get(0)).unwrap();
        assert_eq!(before, after, "a failed transaction must not leave rows behind");
        // After space is back, writing works again and the app did not need a restart.
        conn.execute_batch("PRAGMA max_page_count = 1000;").unwrap();
        conn.execute("INSERT INTO t VALUES (zeroblob(4000))", []).unwrap();
    }

    #[test]
    fn other_database_errors_are_unchanged() {
        let conn = Connection::open_in_memory().unwrap();
        let err: AppError = conn.execute("SELECT * FROM missing_table", []).unwrap_err().into();
        assert!(matches!(err, AppError::Database(_)), "{err:?}");
        assert!(err.to_string().starts_with("database error:"));
    }

    #[test]
    fn both_texts_serialize_as_plain_strings_for_the_screen() {
        let busy = serde_json::to_string(&AppError::DatabaseBusy).unwrap();
        let full = serde_json::to_string(&AppError::DiskFull).unwrap();
        assert!(busy.starts_with("\"database busy:"));
        assert!(full.starts_with("\"disk full:"));
    }
}
