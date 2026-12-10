//! Safety copy taken right before migrations change an existing database.
//!
//! If an upgrade contains a migration that rewrites tables (the UUID and
//! integer-money conversions), a copy of the database as it was is kept in
//! `<app data dir>/backups/pre-migration-<UTC timestamp>.db`. The copy is made
//! with SQLite's `VACUUM INTO`, which gives a consistent, standalone file
//! even while the database is in WAL mode (a plain file copy of `natra.db`
//! could miss data still sitting in the `-wal` file).
//!
//! Nothing is copied for a brand-new database (nothing to protect) or when
//! there is nothing pending (so the folder doesn't grow on every start). The
//! newest `KEEP` copies are kept. If the copy cannot be made, startup stops
//! with an error instead of migrating without a safety net.

use std::fs;
use std::path::{Path, PathBuf};

use chrono::Utc;
use rusqlite::Connection;

use crate::database::migrations::{self, Migration};
use crate::errors::{AppError, AppResult};

/// Same folder the daily Excel backups use (`manager.rs`), whose pruning only
/// touches `*.xlsx`, so these `.db` files are never removed by it.
pub const BACKUP_DIR_NAME: &str = "backups";
const PREFIX: &str = "pre-migration-";
const EXTENSION: &str = "db";
/// How many pre-migration copies to keep.
pub const KEEP: usize = 10;

/// Call right after opening the database and before `migrations::run`.
/// Returns the path of the copy, or `None` if none was needed.
pub fn backup_if_needed(conn: &Connection, db_path: &Path) -> AppResult<Option<PathBuf>> {
    backup_if_needed_for(conn, db_path, migrations::MIGRATIONS)
}

pub(crate) fn backup_if_needed_for(
    conn: &Connection,
    db_path: &Path,
    list: &[Migration],
) -> AppResult<Option<PathBuf>> {
    if !migrations::has_applied_any(conn)? || !migrations::has_pending(conn, list)? {
        return Ok(None);
    }
    let dir = db_path
        .parent()
        .map(|parent| parent.join(BACKUP_DIR_NAME))
        .ok_or_else(|| AppError::Internal("database path has no parent folder".into()))?;
    backup_to_dir(conn, &dir).map(Some)
}

/// Writes a consistent copy of the open database into `dir` and prunes old
/// pre-migration copies.
pub fn backup_to_dir(conn: &Connection, dir: &Path) -> AppResult<PathBuf> {
    fs::create_dir_all(dir)
        .map_err(|e| AppError::Internal(format!("could not create backups folder: {e}")))?;

    let stamp = Utc::now().format("%Y%m%d-%H%M%S").to_string();
    let mut target = dir.join(format!("{PREFIX}{stamp}.{EXTENSION}"));
    let mut n = 1;
    while target.exists() {
        // Two copies in the same second must not overwrite (VACUUM INTO refuses an existing file).
        target = dir.join(format!("{PREFIX}{stamp}-{n}.{EXTENSION}"));
        n += 1;
    }

    let target_str = target.to_string_lossy().into_owned();
    conn.execute("VACUUM INTO ?1", [target_str])
        .map_err(|e| AppError::Internal(format!("pre-migration backup failed: {e}")))?;

    prune(dir, KEEP);
    Ok(target)
}

/// Deletes the oldest pre-migration copies beyond `keep`. Best effort; other
/// files in the folder are never touched.
pub(crate) fn prune(dir: &Path, keep: usize) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    let mut copies: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            name.starts_with(PREFIX) && path.extension().and_then(|e| e.to_str()) == Some(EXTENSION)
        })
        .collect();
    // Names embed a sortable UTC timestamp; compare without the extension so
    // "...-120000" sorts before its same-second sibling "...-120000-1".
    copies.sort_by(|a, b| a.file_stem().cmp(&b.file_stem()));
    if copies.len() > keep {
        for old in &copies[..copies.len() - keep] {
            let _ = fs::remove_file(old);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::Db;

    fn temp_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("natra-premig-{}", crate::ids::new_id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn pre_migration_files(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .map(|rd| rd.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned()).collect())
            .unwrap_or_default();
        names.retain(|n| n.starts_with(PREFIX));
        names.sort();
        names
    }

    #[test]
    fn backup_to_dir_writes_a_complete_standalone_copy() {
        let dir = temp_dir();
        let conn = Connection::open(dir.join("natra.db")).unwrap();
        conn.execute_batch("PRAGMA journal_mode = WAL; CREATE TABLE t(x INTEGER); INSERT INTO t VALUES (7);").unwrap();

        let copy = backup_to_dir(&conn, &dir.join(BACKUP_DIR_NAME)).unwrap();
        assert!(copy.exists());
        let name = copy.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.starts_with("pre-migration-") && name.ends_with(".db"), "got {name}");

        let copied = Connection::open(&copy).unwrap();
        let x: i64 = copied.query_row("SELECT x FROM t", [], |r| r.get(0)).unwrap();
        assert_eq!(x, 7);

        drop(copied);
        drop(conn);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn two_copies_in_the_same_second_do_not_collide() {
        let dir = temp_dir();
        let conn = Connection::open(dir.join("natra.db")).unwrap();
        conn.execute_batch("CREATE TABLE t(x INTEGER);").unwrap();
        let backups = dir.join(BACKUP_DIR_NAME);
        let first = backup_to_dir(&conn, &backups).unwrap();
        let second = backup_to_dir(&conn, &backups).unwrap();
        assert_ne!(first, second);
        assert!(first.exists() && second.exists());
        drop(conn);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn no_copy_for_a_brand_new_database() {
        let dir = temp_dir();
        let db_path = dir.join("natra.db");
        let conn = Connection::open(&db_path).unwrap();
        let list = [Migration::sql("001_a", "CREATE TABLE a(x INTEGER);")];
        assert!(backup_if_needed_for(&conn, &db_path, &list).unwrap().is_none());
        assert!(!dir.join(BACKUP_DIR_NAME).exists());
        drop(conn);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn copy_only_when_an_existing_database_has_pending_migrations() {
        let dir = temp_dir();
        let db_path = dir.join("natra.db");
        let conn = Connection::open(&db_path).unwrap();
        let v1 = [Migration::sql("001_a", "CREATE TABLE a(x INTEGER);")];
        migrations::run_list(&conn, &v1).unwrap();

        // Nothing pending -> no copy.
        assert!(backup_if_needed_for(&conn, &db_path, &v1).unwrap().is_none());

        // A new migration is pending -> copy.
        let v2 = [
            Migration::sql("001_a", "CREATE TABLE a(x INTEGER);"),
            Migration::sql("002_b", "CREATE TABLE b(x INTEGER);"),
        ];
        let copy = backup_if_needed_for(&conn, &db_path, &v2).unwrap().expect("copy made");
        assert!(copy.starts_with(dir.join(BACKUP_DIR_NAME)));
        assert_eq!(pre_migration_files(&dir.join(BACKUP_DIR_NAME)).len(), 1);

        // The copy is the pre-migration state: it has table a but not b.
        let copied = Connection::open(&copy).unwrap();
        let tables: i64 = copied
            .query_row("SELECT COUNT(*) FROM sqlite_master WHERE name IN ('a','b')", [], |r| r.get(0))
            .unwrap();
        assert_eq!(tables, 1);

        drop(copied);
        drop(conn);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn prune_keeps_the_newest_copies_and_leaves_other_files_alone() {
        let dir = temp_dir();
        for i in 0..13 {
            fs::write(dir.join(format!("pre-migration-20260101-0000{i:02}.db")), b"x").unwrap();
        }
        fs::write(dir.join("natra-2026-01-01.xlsx"), b"x").unwrap();
        fs::write(dir.join("unrelated.db"), b"x").unwrap();

        prune(&dir, KEEP);

        let left = pre_migration_files(&dir);
        assert_eq!(left.len(), KEEP);
        assert_eq!(left.first().unwrap(), "pre-migration-20260101-000003.db");
        assert_eq!(left.last().unwrap(), "pre-migration-20260101-000012.db");
        assert!(dir.join("natra-2026-01-01.xlsx").exists());
        assert!(dir.join("unrelated.db").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn upgrading_an_old_database_through_db_init_makes_one_copy_and_a_fresh_install_makes_none() {
        // Fresh install: no copy.
        let fresh = temp_dir();
        drop(Db::init(&fresh.join("natra.db")).unwrap());
        assert!(!fresh.join(BACKUP_DIR_NAME).exists());

        // Existing install that is 3 migrations behind: one copy, taken before migrating.
        let old = temp_dir();
        let old_path = old.join("natra.db");
        {
            let conn = Connection::open(&old_path).unwrap();
            conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
            migrations::run_list(&conn, &migrations::MIGRATIONS[..migrations::MIGRATIONS.len() - 3]).unwrap();
        }
        drop(Db::init(&old_path).unwrap());
        let copies = pre_migration_files(&old.join(BACKUP_DIR_NAME));
        assert_eq!(copies.len(), 1);

        let copy = Connection::open(old.join(BACKUP_DIR_NAME).join(&copies[0])).unwrap();
        let applied: i64 = copy.query_row("SELECT COUNT(*) FROM schema_migrations", [], |r| r.get(0)).unwrap();
        assert_eq!(applied as usize, migrations::MIGRATIONS.len() - 3);

        // Starting again with nothing pending does not add another copy.
        drop(copy);
        drop(Db::init(&old_path).unwrap());
        assert_eq!(pre_migration_files(&old.join(BACKUP_DIR_NAME)).len(), 1);

        let _ = fs::remove_dir_all(&fresh);
        let _ = fs::remove_dir_all(&old);
    }
}
