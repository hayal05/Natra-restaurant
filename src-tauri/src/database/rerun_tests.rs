//! P1-95: running the migrations again on an already migrated database is a
//! no-op. Not just "returns Ok": the schema text, the recorded migrations (and
//! their timestamps) and every row stay exactly as they were, no second
//! pre-migration copy is made, and every migration is recorded exactly once.

use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;

use rusqlite::Connection;

use crate::database::migrations::{self, MIGRATIONS};
use crate::database::pre_migration::BACKUP_DIR_NAME;
use crate::database::Db;

/// Everything that defines the database: every schema object's SQL, then every
/// row of every table (sorted), as text. Two equal snapshots = identical database.
fn snapshot(conn: &Connection) -> String {
    let mut out = String::new();
    let mut stmt = conn
        .prepare("SELECT type, name, coalesce(sql, '') FROM sqlite_master ORDER BY type, name")
        .unwrap();
    let objects: Vec<(String, String, String)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    for (kind, name, sql) in &objects {
        out.push_str(&format!("{kind} {name}: {sql}\n"));
    }
    for (kind, name, _) in &objects {
        if kind != "table" || name.starts_with("sqlite_") {
            continue;
        }
        let mut stmt = conn.prepare(&format!("SELECT * FROM \"{name}\"")).unwrap();
        let n = stmt.column_count();
        let mut rows: Vec<String> = stmt
            .query_map([], |r| {
                let mut cells = Vec::with_capacity(n);
                for i in 0..n {
                    cells.push(format!("{:?}", r.get_ref(i)?));
                }
                Ok(cells.join("|"))
            })
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        rows.sort();
        out.push_str(&format!("-- {name} ({} rows)\n{}\n", rows.len(), rows.join("\n")));
    }
    out
}

fn count(conn: &Connection, sql: &str) -> i64 {
    conn.query_row(sql, [], |r| r.get(0)).unwrap_or_else(|e| panic!("{sql}: {e}"))
}

fn fresh() -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
    conn
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("natra-rerun-{tag}-{}", crate::ids::new_id()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn migration_names_are_unique_and_each_is_recorded_exactly_once() {
    let names: Vec<&str> = MIGRATIONS.iter().map(|m| m.name).collect();
    let unique: HashSet<&&str> = names.iter().collect();
    assert_eq!(unique.len(), names.len(), "duplicate migration name in MIGRATIONS");

    let conn = fresh();
    migrations::run(&conn).unwrap();
    migrations::run(&conn).unwrap();
    assert_eq!(count(&conn, "SELECT count(*) FROM schema_migrations") as usize, MIGRATIONS.len());
    for name in names {
        let n: i64 = conn
            .query_row("SELECT count(*) FROM schema_migrations WHERE filename = ?1", [name], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1, "{name} must be recorded exactly once");
    }
}

#[test]
fn a_second_run_changes_nothing_on_an_empty_database() {
    let conn = fresh();
    migrations::run(&conn).unwrap();
    let before = snapshot(&conn);
    migrations::run(&conn).unwrap();
    migrations::run(&conn).unwrap();
    assert_eq!(snapshot(&conn), before, "schema, recorded migrations and rows are identical");
}

#[test]
fn a_second_run_leaves_real_data_untouched() {
    let conn = fresh();
    migrations::run(&conn).unwrap();
    // A little of everything through the real services, so ids, sync columns and money exist.
    let mut conn = conn;
    crate::services::auth_service::initialize_admin(&mut conn, "admin", "supersecret", "Owner").unwrap();
    let waiter = crate::services::waiter_service::create_waiter(&conn, "Abel", None, None).unwrap();
    conn.execute(
        "INSERT INTO expenses (category, amount, expense_date) VALUES ('Rent', 123456, '2026-11-06 00:00:00')",
        [],
    )
    .unwrap();
    assert!(!waiter.id.is_empty());

    let before = snapshot(&conn);
    migrations::run(&conn).unwrap();
    assert_eq!(snapshot(&conn), before);
    // The outbox did not grow either (a rerun is not a business write).
    assert_eq!(
        count(&conn, "SELECT count(*) FROM sync_queue") as usize,
        crate::sync::queue::pending(&conn, 1000).unwrap().len()
    );
}

#[test]
fn finishing_a_half_migrated_database_then_running_again_is_stable() {
    let conn = fresh();
    let half = MIGRATIONS.len() / 2;
    migrations::run_list(&conn, &MIGRATIONS[..half]).unwrap();
    migrations::run(&conn).unwrap(); // applies only the rest
    assert_eq!(count(&conn, "SELECT count(*) FROM schema_migrations") as usize, MIGRATIONS.len());

    let reference = fresh();
    migrations::run(&reference).unwrap();
    // Same schema as a database migrated in one go (applied_at differs, so compare objects only).
    let objects = |c: &Connection| -> Vec<String> {
        let mut stmt = c.prepare("SELECT type || ' ' || name || ': ' || coalesce(sql, '') FROM sqlite_master ORDER BY 1").unwrap();
        stmt.query_map([], |r| r.get(0)).unwrap().map(|r| r.unwrap()).collect()
    };
    assert_eq!(objects(&conn), objects(&reference));

    let before = snapshot(&conn);
    migrations::run(&conn).unwrap();
    assert_eq!(snapshot(&conn), before);
}

#[test]
fn starting_the_app_twice_changes_nothing_and_makes_no_extra_backup() {
    let dir = temp_dir("start");
    let path = dir.join("natra.db");

    drop(Db::init(&path).unwrap());
    let first = {
        let conn = Connection::open(&path).unwrap();
        snapshot(&conn)
    };
    drop(Db::init(&path).unwrap());
    let second = {
        let conn = Connection::open(&path).unwrap();
        snapshot(&conn)
    };
    assert_eq!(first, second, "a second start leaves the database as it was (device id included)");
    assert!(!dir.join(BACKUP_DIR_NAME).exists(), "nothing was pending, so no pre-migration copy");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn the_upgraded_sample_does_not_change_on_a_second_start() {
    let sample = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("sample").join("sample.db");
    if !sample.exists() {
        eprintln!("SKIPPED the_upgraded_sample_does_not_change_on_a_second_start: {} not found", sample.display());
        return;
    }
    let dir = temp_dir("sample");
    let path = dir.join("natra.db");
    fs::copy(&sample, &path).unwrap();

    drop(Db::init(&path).unwrap());
    let backups = fs::read_dir(dir.join(BACKUP_DIR_NAME)).unwrap().count();
    assert_eq!(backups, 1, "the first start (an upgrade) made exactly one copy");
    let first = snapshot(&Connection::open(&path).unwrap());

    drop(Db::init(&path).unwrap());
    let second = snapshot(&Connection::open(&path).unwrap());
    assert_eq!(first, second, "second start on the upgraded sample: identical schema and rows");
    assert_eq!(fs::read_dir(dir.join(BACKUP_DIR_NAME)).unwrap().count(), 1, "still one copy");

    let _ = fs::remove_dir_all(&dir);
}
