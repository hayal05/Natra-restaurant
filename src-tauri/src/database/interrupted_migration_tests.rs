//! P1-94: a migration that fails midway must leave (a) the live database as it
//! was before that migration, and (b) the pre-migration backup complete and
//! usable, so the owner can always go back. The failure is simulated with
//! migrations that do real damage and then return an error.

use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::Connection;

use crate::database::migrations::{self, Migration};
use crate::database::pre_migration::{backup_if_needed_for, BACKUP_DIR_NAME};
use crate::errors::{AppError, AppResult};

const M001: &str = "CREATE TABLE parent (id INTEGER PRIMARY KEY, name TEXT NOT NULL);
                    CREATE TABLE child (id INTEGER PRIMARY KEY, parent_id INTEGER NOT NULL REFERENCES parent(id), qty INTEGER NOT NULL);
                    INSERT INTO parent (id, name) VALUES (1, 'a'), (2, 'b');
                    INSERT INTO child (id, parent_id, qty) VALUES (1, 1, 10), (2, 1, 20), (3, 2, 30);";
const M002: &str = "ALTER TABLE parent ADD COLUMN note TEXT;";
/// First statement is fine, the second is invalid: the whole file must be undone.
const M_BAD_SQL: &str = "ALTER TABLE parent ADD COLUMN half_done TEXT; THIS IS NOT SQL;";

/// Destroys data, then fails: what a crash in the middle of a table rebuild looks like.
fn damaging_then_failing(conn: &Connection) -> AppResult<()> {
    conn.execute_batch("DROP TABLE child; CREATE TABLE junk (x INTEGER); INSERT INTO junk VALUES (1);")?;
    Err(AppError::Internal("boom: simulated failure halfway".into()))
}

/// The corrected version of the same step.
fn fixed(conn: &Connection) -> AppResult<()> {
    conn.execute_batch("ALTER TABLE child ADD COLUMN memo TEXT;")?;
    Ok(())
}

fn v1() -> Vec<Migration> {
    vec![Migration::sql("001_initial", M001)]
}

fn v2_failing() -> Vec<Migration> {
    vec![
        Migration::sql("001_initial", M001),
        Migration::sql("002_note", M002),
        Migration::code("003_rebuild_child", damaging_then_failing, true),
        Migration::sql("004_never_runs", "CREATE TABLE never_runs (x INTEGER);"),
    ]
}

fn v2_fixed() -> Vec<Migration> {
    vec![
        Migration::sql("001_initial", M001),
        Migration::sql("002_note", M002),
        Migration::code("003_rebuild_child", fixed, true),
        Migration::sql("004_after", "CREATE TABLE after_ok (x INTEGER);"),
    ]
}

fn temp_dir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("natra-interrupted-{}", crate::ids::new_id()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// An "existing installation": v1 applied, data in place, WAL on, FKs on.
fn existing_install(dir: &Path) -> (Connection, PathBuf) {
    let path = dir.join("natra.db");
    let conn = Connection::open(&path).unwrap();
    conn.execute_batch("PRAGMA foreign_keys = ON; PRAGMA journal_mode = WAL;").unwrap();
    migrations::run_list(&conn, &v1()).unwrap();
    (conn, path)
}

fn count(conn: &Connection, sql: &str) -> i64 {
    conn.query_row(sql, [], |r| r.get(0)).unwrap_or_else(|e| panic!("{sql}: {e}"))
}

fn has_table(conn: &Connection, name: &str) -> bool {
    count(conn, &format!("SELECT count(*) FROM sqlite_master WHERE type='table' AND name='{name}'")) == 1
}

fn has_column(conn: &Connection, table: &str, column: &str) -> bool {
    count(conn, &format!("SELECT count(*) FROM pragma_table_info('{table}') WHERE name='{column}'")) == 1
}

fn assert_original_data(conn: &Connection) {
    assert_eq!(count(conn, "SELECT count(*) FROM parent"), 2);
    assert_eq!(count(conn, "SELECT count(*) FROM child"), 3);
    assert_eq!(count(conn, "SELECT sum(qty) FROM child"), 60);
}

#[test]
fn a_failing_migration_is_undone_and_the_backup_is_complete() {
    let dir = temp_dir();
    let (conn, path) = existing_install(&dir);

    // Startup order, as in `Db::init`: copy first, then migrate.
    let backup = backup_if_needed_for(&conn, &path, &v2_failing()).unwrap().expect("a copy is made before migrating");
    let err = migrations::run_list(&conn, &v2_failing()).expect_err("migration 003 fails");
    assert!(err.to_string().contains("boom"), "the real reason is reported: {err}");

    // Live database: 002 stays applied, 003 is rolled back completely, 004 never ran.
    assert!(has_column(&conn, "parent", "note"), "the earlier good migration stays");
    assert!(has_table(&conn, "child"), "the dropped table is back");
    assert!(!has_table(&conn, "junk"), "nothing created by the failed step remains");
    assert!(!has_table(&conn, "never_runs"));
    assert_original_data(&conn);
    assert_eq!(count(&conn, "SELECT count(*) FROM schema_migrations WHERE filename = '003_rebuild_child'"), 0);
    assert_eq!(count(&conn, "SELECT count(*) FROM schema_migrations WHERE filename = '004_never_runs'"), 0);
    assert_eq!(count(&conn, "PRAGMA foreign_keys"), 1, "foreign keys are switched back on after the failure");

    // Backup: a standalone, intact copy of the state BEFORE any migration of this start.
    assert!(backup.starts_with(dir.join(BACKUP_DIR_NAME)));
    let copy = Connection::open(&backup).unwrap();
    assert_eq!(copy.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0)).unwrap(), "ok");
    assert_original_data(&copy);
    assert!(!has_column(&copy, "parent", "note"), "the copy predates migration 002");
    assert_eq!(count(&copy, "SELECT count(*) FROM schema_migrations"), 1);

    drop(copy);
    drop(conn);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_sql_migration_that_fails_on_its_second_statement_leaves_nothing_behind() {
    let dir = temp_dir();
    let (conn, _path) = existing_install(&dir);
    let list = vec![Migration::sql("001_initial", M001), Migration::sql("002_bad", M_BAD_SQL)];

    assert!(migrations::run_list(&conn, &list).is_err());
    assert!(!has_column(&conn, "parent", "half_done"), "the first statement was rolled back too");
    assert_eq!(count(&conn, "SELECT count(*) FROM schema_migrations WHERE filename = '002_bad'"), 0);
    assert_original_data(&conn);

    drop(conn);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn restoring_the_backup_after_a_destroyed_database_and_retrying_with_a_fix_works() {
    let dir = temp_dir();
    let (conn, path) = existing_install(&dir);
    let backup = backup_if_needed_for(&conn, &path, &v2_failing()).unwrap().expect("copy");
    let _ = migrations::run_list(&conn, &v2_failing());

    // Worst case: the live files are lost or garbage (process killed, disk problem).
    drop(conn);
    for suffix in ["", "-wal", "-shm"] {
        let _ = fs::remove_file(format!("{}{suffix}", path.display()));
    }
    fs::write(&path, b"this is not a database").unwrap();
    assert!(Connection::open(&path).and_then(|c| c.query_row("SELECT count(*) FROM parent", [], |r| r.get::<_, i64>(0))).is_err());

    // Restore = copy the backup back; then the fixed migrations run cleanly on it.
    fs::remove_file(&path).unwrap();
    fs::copy(&backup, &path).unwrap();
    let restored = Connection::open(&path).unwrap();
    restored.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
    assert_original_data(&restored);

    migrations::run_list(&restored, &v2_fixed()).expect("the fixed migrations apply to the restored copy");
    assert!(has_column(&restored, "parent", "note"));
    assert!(has_column(&restored, "child", "memo"));
    assert!(has_table(&restored, "after_ok"));
    assert_original_data(&restored);
    assert_eq!(count(&restored, "SELECT count(*) FROM schema_migrations"), 4);
    assert_eq!(restored.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0)).unwrap(), "ok");

    drop(restored);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn the_backup_is_not_changed_by_later_failed_starts() {
    let dir = temp_dir();
    let (conn, path) = existing_install(&dir);
    let backup = backup_if_needed_for(&conn, &path, &v2_failing()).unwrap().expect("copy");
    let before = fs::read(&backup).unwrap();

    for _ in 0..3 {
        assert!(migrations::run_list(&conn, &v2_failing()).is_err());
    }
    assert_eq!(fs::read(&backup).unwrap(), before, "retrying never rewrites the copy");

    drop(conn);
    let _ = fs::remove_dir_all(&dir);
}
