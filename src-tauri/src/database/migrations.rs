//! Migration runner.
//!
//! A migration is either a `.sql` file or a piece of Rust code
//! (`Step::Code`) for steps SQL alone can't do, such as copying data while
//! converting ids. Each one runs once, inside a savepoint: if it fails,
//! everything it did is rolled back and the app refuses to start rather
//! than run on a half-migrated database. Applied names are recorded in
//! `schema_migrations`.

use crate::errors::{AppError, AppResult};
use rusqlite::Connection;

/// A Rust migration: gets the connection (already inside the migration's
/// savepoint) and must not start/commit its own transaction.
pub type CodeMigration = fn(&Connection) -> AppResult<()>;

pub enum Step {
    Sql(&'static str),
    Code(CodeMigration),
}

pub struct Migration {
    /// Recorded in `schema_migrations.filename` (for code migrations use a
    /// name like `020_waiters_uuid`).
    pub name: &'static str,
    pub step: Step,
    /// Turn foreign-key enforcement off while this migration runs (needed for
    /// SQLite's create-new/copy/drop/rename table rebuild). Foreign keys are
    /// switched off *before* the savepoint (the pragma is ignored inside a
    /// transaction), checked with `PRAGMA foreign_key_check` before the
    /// migration is recorded, and restored afterwards.
    pub foreign_keys_off: bool,
}

impl Migration {
    pub const fn sql(name: &'static str, sql: &'static str) -> Self {
        Migration { name, step: Step::Sql(sql), foreign_keys_off: false }
    }

    pub const fn code(name: &'static str, run: CodeMigration, foreign_keys_off: bool) -> Self {
        Migration { name, step: Step::Code(run), foreign_keys_off }
    }
}

pub(crate) const MIGRATIONS: &[Migration] = &[
    Migration::sql("001_initial.sql", include_str!("../../../migrations/001_initial.sql")),
    Migration::sql("002_sales.sql", include_str!("../../../migrations/002_sales.sql")),
    Migration::sql("003_raw_materials.sql", include_str!("../../../migrations/003_raw_materials.sql")),
    Migration::sql("004_expenses.sql", include_str!("../../../migrations/004_expenses.sql")),
    Migration::sql("005_sync.sql", include_str!("../../../migrations/005_sync.sql")),
    Migration::sql("006_backups.sql", include_str!("../../../migrations/006_backups.sql")),
    Migration::sql("007_login_security.sql", include_str!("../../../migrations/007_login_security.sql")),
    Migration::sql("008_waiter_profile_photo.sql", include_str!("../../../migrations/008_waiter_profile_photo.sql")),
    Migration::sql("009_sale_reversal.sql", include_str!("../../../migrations/009_sale_reversal.sql")),
    Migration::sql("010_raw_material_month_closing.sql", include_str!("../../../migrations/010_raw_material_month_closing.sql")),
    Migration::sql("011_raw_material_closing_audit.sql", include_str!("../../../migrations/011_raw_material_closing_audit.sql")),
    Migration::sql("012_guard_closed_material_purchases.sql", include_str!("../../../migrations/012_guard_closed_material_purchases.sql")),
    Migration::sql("013_guard_finalized_financials.sql", include_str!("../../../migrations/013_guard_finalized_financials.sql")),
    Migration::sql("014_currency_scale.sql", include_str!("../../../migrations/014_currency_scale.sql")),
    Migration::sql("015_device_id.sql", include_str!("../../../migrations/015_device_id.sql")),
    Migration::sql("016_restaurant_id.sql", include_str!("../../../migrations/016_restaurant_id.sql")),
    Migration::code("017_waiters_uuid", super::uuid_migrations::waiters_to_uuid, true),
    Migration::code("018_categories_uuid", super::uuid_migrations::categories_to_uuid, true),
    Migration::code("019_items_uuid", super::uuid_migrations::items_to_uuid, true),
    Migration::code("020_raw_materials_uuid", super::uuid_migrations::raw_materials_to_uuid, true),
    Migration::code("021_raw_material_purchases_uuid", super::uuid_migrations::raw_material_purchases_to_uuid, true),
    Migration::code("022_month_closings_uuid", super::uuid_migrations::month_closings_to_uuid, true),
    Migration::code("023_expenses_uuid", super::uuid_migrations::expenses_to_uuid, true),
    Migration::code("024_sales_uuid", super::uuid_migrations::sales_to_uuid, true),
    Migration::code("025_sale_items_uuid", super::uuid_migrations::sale_items_to_uuid, true),
    Migration::code("026_users_uuid", super::uuid_migrations::users_to_uuid, true),
    Migration::code("027_items_money", super::money_migrations::items_money_to_minor, true),
    Migration::code("028_sales_money", super::money_migrations::sales_money_to_minor, true),
    Migration::code("029_purchases_money", super::money_migrations::purchases_money_to_minor, true),
    Migration::code("030_expenses_money", super::money_migrations::expenses_money_to_minor, true),
    Migration::code("031_month_closing_money", super::money_migrations::month_closing_money_to_minor, true),
    Migration::sql("032_updated_at.sql", include_str!("../../../migrations/032_updated_at.sql")),
    Migration::sql("033_sync_queue_uuid.sql", include_str!("../../../migrations/033_sync_queue_uuid.sql")),
    Migration::sql("034_drop_turso_columns.sql", include_str!("../../../migrations/034_drop_turso_columns.sql")),
    Migration::sql("035_sync_connection.sql", include_str!("../../../migrations/035_sync_connection.sql")),
    Migration::sql("036_sync_cursor.sql", include_str!("../../../migrations/036_sync_cursor.sql")),
];

pub fn run(conn: &Connection) -> AppResult<()> {
    run_list(conn, MIGRATIONS)
}

/// Runs every migration in `list` that is not yet recorded, in order.
/// Split out from `run` so tests can use a custom list.
pub(crate) fn run_list(conn: &Connection, list: &[Migration]) -> AppResult<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_migrations (
            filename TEXT PRIMARY KEY,
            applied_at TEXT NOT NULL DEFAULT (datetime('now'))
        );",
    )?;

    for migration in list {
        let already_applied: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE filename = ?1)",
            [migration.name],
            |row| row.get(0),
        )?;
        if already_applied { continue; }

        if migration.foreign_keys_off {
            let was_on = foreign_keys_enabled(conn)?;
            conn.execute_batch("PRAGMA foreign_keys = OFF")?;
            if foreign_keys_enabled(conn)? {
                return Err(AppError::Internal(format!(
                    "cannot switch foreign keys off for migration {} (already inside a transaction?)",
                    migration.name
                )));
            }
            let result = apply(conn, migration);
            if was_on {
                conn.execute_batch("PRAGMA foreign_keys = ON")?;
            }
            result?;
        } else {
            apply(conn, migration)?;
        }
    }
    Ok(())
}

fn apply(conn: &Connection, migration: &Migration) -> AppResult<()> {
    conn.execute_batch("SAVEPOINT natra_migration")?;
    let applied = (|| -> AppResult<()> {
        match &migration.step {
            Step::Sql(sql) => conn.execute_batch(sql)?,
            Step::Code(run) => run(conn)?,
        }
        if migration.foreign_keys_off {
            assert_no_foreign_key_violations(conn)?;
        }
        conn.execute("INSERT INTO schema_migrations (filename) VALUES (?1)", [migration.name])?;
        Ok(())
    })();
    if let Err(err) = applied {
        conn.execute_batch("ROLLBACK TO natra_migration; RELEASE natra_migration")?;
        return Err(err);
    }
    conn.execute_batch("RELEASE natra_migration")?;
    Ok(())
}

/// P5-18: names recorded in `schema_migrations` that this build does not know. A non-empty answer means the
/// database was last used by a NEWER build; running this older code on it could misread columns or money scale,
/// so startup must refuse (nothing is changed, no backup is made). Empty for a new or ordinary database.
pub(crate) fn unknown_applied(conn: &Connection, list: &[Migration]) -> AppResult<Vec<String>> {
    let table_exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'schema_migrations')",
        [],
        |row| row.get(0),
    )?;
    if !table_exists {
        return Ok(Vec::new());
    }
    let mut stmt = conn.prepare("SELECT filename FROM schema_migrations ORDER BY filename")?;
    let names = stmt.query_map([], |row| row.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>()?;
    Ok(names.into_iter().filter(|n| !list.iter().any(|m| m.name == n.as_str())).collect())
}

/// The refusal text for `unknown_applied` (plain words; starts with `newer data:` so a screen can recognise it).
pub(crate) fn refuse_newer_database(conn: &Connection, list: &[Migration]) -> AppResult<()> {
    let unknown = unknown_applied(conn, list)?;
    if unknown.is_empty() {
        return Ok(());
    }
    Err(AppError::Internal(format!(
        "newer data: this database was last used by a newer version of NATRA (it contains {} change(s) this version does not know, e.g. {}). Install the newer version again; do not use this older one. Your data was not changed.",
        unknown.len(),
        unknown[0]
    )))
}

/// True if at least one migration has been recorded, i.e. this is an
/// existing database and not a brand-new empty file.
pub(crate) fn has_applied_any(conn: &Connection) -> AppResult<bool> {
    let table_exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'schema_migrations')",
        [],
        |row| row.get(0),
    )?;
    if !table_exists {
        return Ok(false);
    }
    Ok(conn.query_row("SELECT EXISTS(SELECT 1 FROM schema_migrations)", [], |row| row.get(0))?)
}

/// True if some migration in `list` has not been applied yet.
pub(crate) fn has_pending(conn: &Connection, list: &[Migration]) -> AppResult<bool> {
    if !has_applied_any(conn)? {
        return Ok(!list.is_empty());
    }
    for migration in list {
        let applied: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE filename = ?1)",
            [migration.name],
            |row| row.get(0),
        )?;
        if !applied {
            return Ok(true);
        }
    }
    Ok(false)
}

fn foreign_keys_enabled(conn: &Connection) -> AppResult<bool> {
    let on: i64 = conn.query_row("PRAGMA foreign_keys", [], |row| row.get(0))?;
    Ok(on != 0)
}

fn assert_no_foreign_key_violations(conn: &Connection) -> AppResult<()> {
    let mut stmt = conn.prepare("PRAGMA foreign_key_check")?;
    let mut rows = stmt.query([])?;
    if let Some(row) = rows.next()? {
        let table: String = row.get(0)?;
        return Err(AppError::Internal(format!(
            "foreign key violation in table {table} after migration"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    // ---- Rust-code migrations (P1-07) ----

    fn create_demo_and_insert(conn: &Connection) -> AppResult<()> {
        conn.execute("CREATE TABLE demo(x INTEGER)", [])?;
        conn.execute("INSERT INTO demo(x) VALUES (42)", [])?;
        Ok(())
    }

    fn create_then_fail(conn: &Connection) -> AppResult<()> {
        conn.execute("CREATE TABLE should_not_remain_code(x INTEGER)", [])?;
        Err(AppError::Internal("boom".into()))
    }

    fn insert_into_t(conn: &Connection) -> AppResult<()> {
        conn.execute("INSERT INTO t(v) VALUES ('from-code')", [])?;
        Ok(())
    }

    fn record_fk_state(conn: &Connection) -> AppResult<()> {
        let fk: i64 = conn.query_row("PRAGMA foreign_keys", [], |r| r.get(0))?;
        conn.execute("CREATE TABLE fk_state(v INTEGER)", [])?;
        conn.execute("INSERT INTO fk_state(v) VALUES (?1)", [fk])?;
        Ok(())
    }

    fn orphan_child(conn: &Connection) -> AppResult<()> {
        conn.execute("INSERT INTO child(parent_id) VALUES (999)", [])?;
        Ok(())
    }

    fn count(conn: &Connection, sql: &str) -> i64 {
        conn.query_row(sql, [], |r| r.get(0)).unwrap()
    }

    #[test]
    fn code_migration_runs_once_and_is_recorded() {
        let conn = Connection::open_in_memory().unwrap();
        let list = [Migration::code("900_demo", create_demo_and_insert, false)];
        run_list(&conn, &list).unwrap();
        run_list(&conn, &list).unwrap(); // second run must do nothing (would fail on CREATE TABLE)
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM demo"), 1);
        assert_eq!(count(&conn, "SELECT x FROM demo"), 42);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM schema_migrations WHERE filename='900_demo'"), 1);
    }

    #[test]
    fn failing_code_migration_rolls_back_and_stops_the_run() {
        let conn = Connection::open_in_memory().unwrap();
        let list = [
            Migration::code("901_fails", create_then_fail, false),
            Migration::sql("902_never_runs", "CREATE TABLE never_created(x INTEGER);"),
        ];
        assert!(run_list(&conn, &list).is_err());
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sqlite_master WHERE name IN ('should_not_remain_code','never_created')"), 0);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM schema_migrations"), 0);
    }

    #[test]
    fn sql_and_code_migrations_run_in_listed_order() {
        let conn = Connection::open_in_memory().unwrap();
        let list = [
            Migration::sql("910_table", "CREATE TABLE t(v TEXT);"),
            Migration::code("911_row", insert_into_t, false),
            Migration::sql("912_after", "UPDATE t SET v = v || '+sql';"),
        ];
        run_list(&conn, &list).unwrap();
        let v: String = conn.query_row("SELECT v FROM t", [], |r| r.get(0)).unwrap();
        assert_eq!(v, "from-code+sql");
    }

    #[test]
    fn foreign_keys_off_during_migration_and_restored_after() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON").unwrap();
        run_list(&conn, &[Migration::code("920_fk", record_fk_state, true)]).unwrap();
        assert_eq!(count(&conn, "SELECT v FROM fk_state"), 0, "foreign keys must be off inside the migration");
        assert_eq!(count(&conn, "PRAGMA foreign_keys"), 1, "foreign keys must be back on afterwards");

        // A migration that does not ask for it runs with them on.
        run_list(&conn, &[Migration::code("921_fk_on", |c| {
            let fk: i64 = c.query_row("PRAGMA foreign_keys", [], |r| r.get(0))?;
            c.execute("INSERT INTO fk_state(v) VALUES (?1)", [fk])?;
            Ok(())
        }, false)]).unwrap();
        assert_eq!(count(&conn, "SELECT MAX(v) FROM fk_state"), 1);
    }

    #[test]
    fn foreign_key_violation_after_a_fk_off_migration_is_rejected_and_rolled_back() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON").unwrap();
        let list = [
            Migration::sql("930_tables", "CREATE TABLE parent(id INTEGER PRIMARY KEY); CREATE TABLE child(id INTEGER PRIMARY KEY, parent_id INTEGER REFERENCES parent(id));"),
            Migration::code("931_orphan", orphan_child, true),
        ];
        assert!(run_list(&conn, &list).is_err());
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM child"), 0);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM schema_migrations WHERE filename='931_orphan'"), 0);
        assert_eq!(count(&conn, "PRAGMA foreign_keys"), 1, "foreign keys must be restored even after a failure");
    }


    #[test]
    fn migrations_apply_cleanly_and_are_idempotent() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        run(&conn).unwrap();
        run(&conn).unwrap();
        let profile_photo_column: i64 = conn.query_row(
            "SELECT COUNT(*) FROM pragma_table_info('waiters') WHERE name = 'profile_photo'", [], |row| row.get(0)
        ).unwrap();
        assert_eq!(profile_photo_column, 1);
    }
    #[test]
    fn closing_schema_constraints_and_idempotence() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON").unwrap();
        run(&conn).unwrap();
        run(&conn).unwrap();
        conn.execute("INSERT INTO raw_materials(name,unit) VALUES ('Meat','kg')", []).unwrap();
        // closing and material ids are UUID strings since migrations 020/022
        let meat: String = conn.query_row("SELECT id FROM raw_materials WHERE name='Meat'", [], |r| r.get(0)).unwrap();
        conn.execute("INSERT INTO raw_material_month_closings(period_month) VALUES ('2026-10-01')", []).unwrap();
        let closing: String = conn.query_row("SELECT id FROM raw_material_month_closings", [], |r| r.get(0)).unwrap();
        assert!(conn.execute("INSERT INTO raw_material_month_closings(period_month) VALUES ('2026-10-01')", []).is_err());
        assert!(conn.execute("INSERT INTO raw_material_month_closings(period_month) VALUES ('2026-10-15')", []).is_err());
        conn.execute("INSERT INTO raw_material_month_closing_lines(closing_id,raw_material_id,purchased_quantity,purchased_value,remaining_quantity,closing_value) VALUES(?1,?2,20,6000,5,1500)", [&closing, &meat]).unwrap();
        let line: String = conn.query_row("SELECT id FROM raw_material_month_closing_lines", [], |r| r.get(0)).unwrap();
        assert!(conn.execute("INSERT INTO raw_material_month_closing_lines(closing_id,raw_material_id) VALUES(?1,?2)", [&closing, &meat]).is_err());
        assert!(conn.execute("UPDATE raw_material_month_closing_lines SET remaining_quantity=21 WHERE id=?1", [&line]).is_err());
        assert!(conn.execute("UPDATE raw_material_month_closings SET status='closed' WHERE id=?1", [&closing]).is_err());
        conn.execute("UPDATE raw_material_month_closings SET status='closed',closed_at=datetime('now') WHERE id=?1", [&closing]).unwrap();
        let value: f64 = conn.query_row("SELECT closing_value FROM raw_material_month_closing_lines WHERE id=?1", [&line], |r| r.get(0)).unwrap();
        assert_eq!(value, 1500.0);
    }

    #[test]
    fn failed_sql_batch_rolls_back_in_savepoint() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("SAVEPOINT natra_migration").unwrap();
        assert!(conn.execute_batch("CREATE TABLE should_not_remain(x INTEGER); NOT VALID SQL;").is_err());
        conn.execute_batch("ROLLBACK TO natra_migration; RELEASE natra_migration").unwrap();
        let exists: i64 = conn.query_row("SELECT COUNT(*) FROM sqlite_master WHERE name='should_not_remain'", [], |r| r.get(0)).unwrap();
        assert_eq!(exists, 0);
    }

    #[test]
    fn finalized_month_protects_purchases_across_eat_boundary() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON").unwrap();
        run(&conn).unwrap();
        conn.execute("INSERT INTO raw_materials(name,unit) VALUES('Oil','L')",[]).unwrap();
        // material and purchase ids are UUID strings since migrations 020/021
        let oil: String = conn.query_row("SELECT id FROM raw_materials WHERE name='Oil'", [], |r| r.get(0)).unwrap();
        let add = |quantity: i64, total: i64, date: &str| {
            conn.execute(
                "INSERT INTO raw_material_purchases(raw_material_id,quantity,unit_cost,total_cost,purchase_date) VALUES(?1,?2,100,?3,?4)",
                rusqlite::params![oil, quantity, total, date],
            )
        };
        add(2, 200, "2025-09-30 21:30:00").unwrap();
        let first: String = conn.query_row("SELECT id FROM raw_material_purchases", [], |r| r.get(0)).unwrap();
        conn.execute("INSERT INTO raw_material_month_closings(period_month,status,closed_at) VALUES('2025-10-01','closed',datetime('now'))",[]).unwrap();
        assert!(add(1, 100, "2025-10-01 13:00:00").is_err());
        assert!(conn.execute("UPDATE raw_material_purchases SET total_cost=201 WHERE id=?1", [&first]).is_err());
        assert!(conn.execute("DELETE FROM raw_material_purchases WHERE id=?1", [&first]).is_err());
        add(1, 100, "2025-11-02 12:00:00").unwrap();
        conn.execute("UPDATE raw_material_month_closings SET status='draft',closed_at=NULL WHERE period_month='2025-10-01'",[]).unwrap();
        add(1, 100, "2025-10-02 12:00:00").unwrap();
    }

    #[test]
    fn finalized_financials_are_protected_without_blocking_settlements() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys=ON").unwrap();
        run(&conn).unwrap();
        conn.execute("INSERT INTO waiters(full_name) VALUES('Test')",[]).unwrap();
        conn.execute("INSERT INTO sales(waiter_id,total_amount,total_cost,created_at) VALUES((SELECT id FROM waiters LIMIT 1),100,20,'2025-10-05 00:00:00')",[]).unwrap();
        conn.execute("INSERT INTO expenses(category,amount,expense_date) VALUES('Rent',25,'2025-10-05 00:00:00')",[]).unwrap();
        conn.execute("INSERT INTO raw_material_month_closings(period_month,status,closed_at) VALUES('2025-10-01','closed',datetime('now'))",[]).unwrap();
        assert!(conn.execute("UPDATE sales SET total_amount=101 WHERE waiter_id=(SELECT id FROM waiters LIMIT 1)",[]).is_err());
        assert!(conn.execute("UPDATE sales SET is_reversed=1 WHERE waiter_id=(SELECT id FROM waiters LIMIT 1)",[]).is_err());
        assert!(conn.execute("INSERT INTO expenses(category,amount,expense_date) VALUES('Rent',5,'2025-10-06 00:00:00')",[]).is_err());
        assert!(conn.execute("DELETE FROM expenses WHERE category='Rent'",[]).is_err());
        conn.execute("UPDATE sales SET is_settled=1 WHERE waiter_id=(SELECT id FROM waiters LIMIT 1)",[]).unwrap();
        conn.execute("UPDATE raw_material_month_closings SET status='draft',closed_at=NULL WHERE period_month='2025-10-01'",[]).unwrap();
        conn.execute("UPDATE sales SET total_amount=101 WHERE waiter_id=(SELECT id FROM waiters LIMIT 1)",[]).unwrap();
    }

}
