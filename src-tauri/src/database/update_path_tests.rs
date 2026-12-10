//! P5-18: installing a newer build over an older one keeps the data, and an older build never runs on newer data.
//!
//! "Older build" = a database file that only has the first N migrations applied (what that build would have left
//! behind). "Newer build" = the full list, started through the real `Db::init`.

use std::path::PathBuf;

use rusqlite::Connection;

use crate::database::migrations::{self, MIGRATIONS};
use crate::database::pre_migration::BACKUP_DIR_NAME;
use crate::database::Db;

fn temp_dir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("natra-update-{}", crate::ids::new_id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn pre_migration_copies(dir: &std::path::Path) -> usize {
    std::fs::read_dir(dir.join(BACKUP_DIR_NAME))
        .map(|rd| rd.flatten().filter(|e| e.file_name().to_string_lossy().starts_with("pre-migration-")).count())
        .unwrap_or(0)
}

/// A file as an older build left it: the first `n` migrations, plus one category row.
fn old_build_file(dir: &std::path::Path, n: usize) -> PathBuf {
    let path = dir.join("natra.db");
    let conn = Connection::open(&path).unwrap();
    // Real builds ran in WAL mode (see Db::init), so the fixture does too. Without this, the first open by
    // Db::init would switch the file from rollback to WAL and rewrite its header, even when it then refuses.
    conn.execute_batch("PRAGMA foreign_keys = ON; PRAGMA journal_mode = WAL;").unwrap();
    migrations::run_list(&conn, &MIGRATIONS[..n]).unwrap();
    conn.execute("INSERT INTO categories (name) VALUES ('Drinks')", []).unwrap();
    path
}

#[test]
fn a_newer_build_started_over_older_data_keeps_the_data_and_makes_one_safety_copy() {
    let dir = temp_dir();
    let path = old_build_file(&dir, 16); // the last build before the UUID work
    assert_eq!(pre_migration_copies(&dir), 0);

    let db = Db::init(&path).expect("the newer build must open the older data");
    {
        let conn = db.lock();
        let name: String = conn.query_row("SELECT name FROM categories", [], |r| r.get(0)).unwrap();
        assert_eq!(name, "Drinks");
        let applied: i64 = conn.query_row("SELECT COUNT(*) FROM schema_migrations", [], |r| r.get(0)).unwrap();
        assert_eq!(applied as usize, MIGRATIONS.len());
        let id: String = conn.query_row("SELECT id FROM categories", [], |r| r.get(0)).unwrap();
        assert_eq!(id.len(), 36, "the category now has a UUID id");
    }
    assert_eq!(pre_migration_copies(&dir), 1, "exactly one safety copy before the upgrade");
    drop(db);

    // Starting the same build again is a plain restart: nothing pending, no second copy, data unchanged.
    let db = Db::init(&path).unwrap();
    let n: i64 = db.lock().query_row("SELECT COUNT(*) FROM categories", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 1);
    assert_eq!(pre_migration_copies(&dir), 1);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_safety_copy_holds_the_data_as_the_older_build_left_it() {
    let dir = temp_dir();
    let path = old_build_file(&dir, 16);
    drop(Db::init(&path).unwrap());
    let copy = std::fs::read_dir(dir.join(BACKUP_DIR_NAME))
        .unwrap()
        .flatten()
        .find(|e| e.file_name().to_string_lossy().starts_with("pre-migration-"))
        .expect("a safety copy exists")
        .path();
    let conn = Connection::open(copy).unwrap();
    let applied: i64 = conn.query_row("SELECT COUNT(*) FROM schema_migrations", [], |r| r.get(0)).unwrap();
    assert_eq!(applied, 16, "the copy is the old schema, ready to be restored by the older build");
    let name: String = conn.query_row("SELECT name FROM categories", [], |r| r.get(0)).unwrap();
    assert_eq!(name, "Drinks");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_older_build_refuses_data_a_newer_build_has_already_changed() {
    let dir = temp_dir();
    let path = old_build_file(&dir, MIGRATIONS.len());
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute("INSERT INTO schema_migrations (filename) VALUES ('999_from_a_future_build')", []).unwrap();
    }
    let before = std::fs::read(&path).unwrap();

    let err = match Db::init(&path) {
        Ok(_) => panic!("must refuse"),
        Err(e) => e.to_string(),
    };
    assert!(err.starts_with("internal error: newer data:"), "{err}");
    assert!(err.contains("999_from_a_future_build"), "{err}");
    assert!(err.contains("Your data was not changed"), "{err}");
    assert_eq!(pre_migration_copies(&dir), 0, "a refusal makes no copy");
    // The refusal reads only: the main file is byte for byte what it was (WAL mode may add -wal/-shm files).
    assert_eq!(std::fs::read(&path).unwrap(), before);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_guard_ignores_new_and_ordinary_databases() {
    let conn = Connection::open_in_memory().unwrap();
    assert!(migrations::unknown_applied(&conn, MIGRATIONS).unwrap().is_empty(), "no table yet");
    migrations::run(&conn).unwrap();
    assert!(migrations::unknown_applied(&conn, MIGRATIONS).unwrap().is_empty(), "fully migrated");
    migrations::refuse_newer_database(&conn, MIGRATIONS).unwrap();
    // An older build's list (a prefix) sees the newer names as unknown.
    let older = &MIGRATIONS[..20];
    let unknown = migrations::unknown_applied(&conn, older).unwrap();
    assert_eq!(unknown.len(), MIGRATIONS.len() - 20);
    assert!(migrations::refuse_newer_database(&conn, older).is_err());
}
