//! SQLite's "create new / copy / drop / rename" table rebuild (P1-09).
//!
//! SQLite can't change a primary-key type or add many constraints with
//! `ALTER TABLE`, so the documented way is to build a new table, copy the
//! rows, drop the old table and rename the new one. This helper does that
//! safely. It is meant to be called from a code migration registered with
//! `foreign_keys_off: true` (see `migrations.rs`), so it runs inside that
//! migration's savepoint and a failure rolls everything back.
//!
//! What it guarantees:
//! - refuses to run with foreign keys ON (dropping a parent table with FKs on
//!   silently deletes/cascades child rows);
//! - the new table has exactly as many rows as the old one, or it errors;
//! - references to the table in other tables, views and triggers keep working
//!   (the rename runs with `legacy_alter_table` so nothing is rewritten);
//! - indexes and triggers on the old table disappear with it, so the caller
//!   passes `after_sql` to recreate them.

use crate::errors::{AppError, AppResult};
use rusqlite::Connection;

pub struct TableRebuild<'a> {
    /// Table to rebuild (letters, digits and `_` only).
    pub table: &'a str,
    /// Column definitions and table constraints for the NEW table: the text
    /// that goes between the parentheses of `CREATE TABLE x (...)`.
    pub columns_sql: &'a str,
    /// `(new_column, expression)` pairs. Each expression is SQL evaluated per
    /// row of the OLD table (alias `old`) and of any `joins_sql` tables, e.g.
    /// `("full_name", "old.full_name")` or `("id", "m.new_id")`. Columns not
    /// listed get their DEFAULT.
    pub copy: &'a [(&'a str, &'a str)],
    /// Optional `FROM` extras after the old table (joins against a mapping
    /// table). The old table is aliased `old`, so write e.g.
    /// `LEFT JOIN id_map m ON m.old_id = old.id`.
    pub joins_sql: &'a str,
    /// Run after the rename: `CREATE INDEX ...`, `CREATE TRIGGER ...`.
    pub after_sql: &'a str,
}

/// Rebuilds `spec.table`. Returns the number of rows copied.
pub fn rebuild_table(conn: &Connection, spec: &TableRebuild) -> AppResult<usize> {
    check_ident(spec.table)?;
    if spec.copy.is_empty() {
        return Err(AppError::Internal("rebuild_table: no columns to copy".into()));
    }
    for (column, _) in spec.copy {
        check_ident(column)?;
    }

    let fk_on: i64 = conn.query_row("PRAGMA foreign_keys", [], |r| r.get(0))?;
    if fk_on != 0 {
        return Err(AppError::Internal(format!(
            "rebuild_table({}): foreign keys must be OFF (register the migration with foreign_keys_off = true)",
            spec.table
        )));
    }

    let table = spec.table;
    let new_table = format!("{table}_rebuild_new");
    let old_count: i64 = conn.query_row(&format!("SELECT COUNT(*) FROM \"{table}\""), [], |r| r.get(0))?;

    conn.execute_batch(&format!("DROP TABLE IF EXISTS \"{new_table}\""))?;
    conn.execute_batch(&format!("CREATE TABLE \"{new_table}\" ({})", spec.columns_sql))?;

    let columns = spec.copy.iter().map(|(c, _)| format!("\"{c}\"")).collect::<Vec<_>>().join(", ");
    let exprs = spec.copy.iter().map(|(_, e)| *e).collect::<Vec<_>>().join(", ");
    let copied = conn.execute(
        &format!("INSERT INTO \"{new_table}\" ({columns}) SELECT {exprs} FROM \"{table}\" AS old {}", spec.joins_sql),
        [],
    )?;

    let new_count: i64 = conn.query_row(&format!("SELECT COUNT(*) FROM \"{new_table}\""), [], |r| r.get(0))?;
    if new_count != old_count || copied as i64 != old_count {
        return Err(AppError::Internal(format!(
            "rebuild_table({table}): row count changed ({old_count} -> {new_count}); a join in the copy dropped or duplicated rows"
        )));
    }

    let old_seq = autoincrement_counter(conn, table)?;
    conn.execute_batch(&format!("DROP TABLE \"{table}\""))?;

    // legacy_alter_table: don't rewrite or re-validate references to `table`
    // held by other tables, views and triggers (they were left pointing at
    // the dropped name on purpose and now resolve to the new table).
    conn.execute_batch("PRAGMA legacy_alter_table = ON")?;
    let renamed = conn.execute_batch(&format!("ALTER TABLE \"{new_table}\" RENAME TO \"{table}\""));
    conn.execute_batch("PRAGMA legacy_alter_table = OFF")?;
    renamed?;

    // An AUTOINCREMENT table must not hand out ids it already used (e.g. the
    // last rows were deleted before the rebuild).
    if let Some(seq) = old_seq {
        conn.execute("UPDATE sqlite_sequence SET seq = MAX(seq, ?1) WHERE name = ?2", rusqlite::params![seq, table])?;
    }

    if !spec.after_sql.trim().is_empty() {
        conn.execute_batch(spec.after_sql)?;
    }
    Ok(copied)
}

/// Current AUTOINCREMENT counter of `table`, if it has one.
fn autoincrement_counter(conn: &Connection, table: &str) -> AppResult<Option<i64>> {
    let has_sequence_table: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'sqlite_sequence')",
        [],
        |r| r.get(0),
    )?;
    if !has_sequence_table {
        return Ok(None);
    }
    let mut stmt = conn.prepare("SELECT seq FROM sqlite_sequence WHERE name = ?1")?;
    let mut rows = stmt.query([table])?;
    Ok(match rows.next()? {
        Some(row) => Some(row.get(0)?),
        None => None,
    })
}

/// SQL of the indexes and triggers currently defined on `table`
/// (auto-created indexes have no SQL and are skipped).
pub fn index_and_trigger_sql(conn: &Connection, table: &str) -> AppResult<String> {
    let mut stmt = conn.prepare(
        "SELECT sql FROM sqlite_master WHERE tbl_name = ?1 AND type IN ('index','trigger') AND sql IS NOT NULL ORDER BY type DESC, name",
    )?;
    let rows = stmt.query_map([table], |r| r.get::<_, String>(0))?;
    let mut out = String::new();
    for sql in rows {
        out.push_str(&sql?);
        out.push_str(";\n");
    }
    Ok(out)
}

/// Rebuilds `table` with an edited `CREATE TABLE` statement and the same
/// columns, rows, indexes and triggers. Used when only a constraint changes
/// (for example to point a foreign key at a different parent column).
/// `edit` receives the table's current `CREATE TABLE` text; if it returns the
/// text unchanged that is an error (the expected text was not found).
pub fn rebuild_with_edited_schema(conn: &Connection, table: &str, edit: impl Fn(&str) -> String) -> AppResult<usize> {
    check_ident(table)?;
    let create_sql: String = conn.query_row(
        "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = ?1",
        [table],
        |r| r.get(0),
    )?;
    let edited = edit(&create_sql);
    if edited == create_sql {
        return Err(AppError::Internal(format!("rebuild_with_edited_schema({table}): the schema edit changed nothing")));
    }
    let (open, close) = match (edited.find('('), edited.rfind(')')) {
        (Some(o), Some(c)) if o < c => (o, c),
        _ => return Err(AppError::Internal(format!("rebuild_with_edited_schema({table}): cannot read CREATE TABLE text"))),
    };
    let columns_sql = &edited[open + 1..close];

    let names: Vec<String> = {
        let mut stmt = conn.prepare("SELECT name FROM pragma_table_info(?1) ORDER BY cid")?;
        let rows = stmt.query_map([table], |r| r.get(0))?;
        rows.collect::<Result<_, _>>()?
    };
    let exprs: Vec<String> = names.iter().map(|n| format!("old.\"{n}\"")).collect();
    let copy: Vec<(&str, &str)> = names.iter().zip(exprs.iter()).map(|(n, e)| (n.as_str(), e.as_str())).collect();

    let after_sql = index_and_trigger_sql(conn, table)?;
    rebuild_table(
        conn,
        &TableRebuild { table, columns_sql, copy: &copy, joins_sql: "", after_sql: &after_sql },
    )
}

fn check_ident(name: &str) -> AppResult<()> {
    if !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        Ok(())
    } else {
        Err(AppError::Internal(format!("rebuild_table: invalid identifier '{name}'")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::migrations::{run_list, Migration};

    fn count(conn: &Connection, sql: &str) -> i64 {
        conn.query_row(sql, [], |r| r.get(0)).unwrap()
    }

    /// Dummy `people` table (INTEGER id) with an index, a trigger, a child
    /// table that references it and a view that reads it.
    fn dummy(conn: &Connection) {
        conn.execute_batch(
            "CREATE TABLE people(id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL);
             CREATE INDEX idx_people_name ON people(name);
             CREATE TABLE audit(msg TEXT);
             CREATE TRIGGER trg_people_ins AFTER INSERT ON people BEGIN INSERT INTO audit(msg) VALUES ('added ' || NEW.name); END;
             CREATE TABLE pets(id INTEGER PRIMARY KEY, owner_id INTEGER REFERENCES people(id), pet TEXT);
             CREATE VIEW v_people AS SELECT name FROM people;
             INSERT INTO people(name) VALUES ('Ann'), ('Bob'), ('Cy');
             INSERT INTO pets(owner_id, pet) VALUES (1,'cat'), (2,'dog'), (2,'fish');
             DELETE FROM audit;",
        )
        .unwrap();
    }

    const NEW_COLUMNS: &str = "id TEXT PRIMARY KEY NOT NULL, name TEXT NOT NULL, note TEXT NOT NULL DEFAULT 'x'";
    const AFTER: &str = "CREATE INDEX idx_people_name ON people(name);
        CREATE TRIGGER trg_people_ins AFTER INSERT ON people BEGIN INSERT INTO audit(msg) VALUES ('added ' || NEW.name); END;";

    fn spec<'a>() -> TableRebuild<'a> {
        TableRebuild {
            table: "people",
            columns_sql: NEW_COLUMNS,
            copy: &[("id", "'p-' || old.id"), ("name", "old.name")],
            joins_sql: "",
            after_sql: AFTER,
        }
    }

    #[test]
    fn rebuilds_table_keeps_rows_and_converts_ids() {
        let conn = Connection::open_in_memory().unwrap();
        dummy(&conn);
        conn.execute_batch("PRAGMA foreign_keys = OFF").unwrap();

        assert_eq!(rebuild_table(&conn, &spec()).unwrap(), 3);

        assert_eq!(count(&conn, "SELECT COUNT(*) FROM people"), 3);
        let id: String = conn.query_row("SELECT id FROM people WHERE name='Bob'", [], |r| r.get(0)).unwrap();
        assert_eq!(id, "p-2");
        let ty: String = conn
            .query_row("SELECT type FROM pragma_table_info('people') WHERE name='id'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(ty, "TEXT");
        // temporary table is gone
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sqlite_master WHERE name = 'people_rebuild_new'"), 0);
    }

    #[test]
    fn indexes_triggers_and_views_work_after_the_rebuild() {
        let conn = Connection::open_in_memory().unwrap();
        dummy(&conn);
        conn.execute_batch("PRAGMA foreign_keys = OFF").unwrap();
        rebuild_table(&conn, &spec()).unwrap();

        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name='idx_people_name'"), 1);
        conn.execute("INSERT INTO people(id, name) VALUES ('p-9', 'Di')", []).unwrap();
        let msg: String = conn.query_row("SELECT msg FROM audit", [], |r| r.get(0)).unwrap();
        assert_eq!(msg, "added Di");
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM v_people"), 4);
        // the child table still points at `people`
        let sql: String = conn.query_row("SELECT sql FROM sqlite_master WHERE name='pets'", [], |r| r.get(0)).unwrap();
        assert!(sql.contains("REFERENCES people") || sql.contains("REFERENCES \"people\""), "{sql}");
    }

    #[test]
    fn joins_can_map_old_ids_to_new_ones() {
        let conn = Connection::open_in_memory().unwrap();
        dummy(&conn);
        conn.execute_batch(
            "PRAGMA foreign_keys = OFF;
             CREATE TABLE id_map(old_id INTEGER PRIMARY KEY, new_id TEXT NOT NULL);
             INSERT INTO id_map VALUES (1,'uuid-a'),(2,'uuid-b'),(3,'uuid-c');",
        )
        .unwrap();
        let s = TableRebuild {
            copy: &[("id", "m.new_id"), ("name", "old.name")],
            joins_sql: "JOIN id_map m ON m.old_id = old.id",
            ..spec()
        };
        rebuild_table(&conn, &s).unwrap();
        let id: String = conn.query_row("SELECT id FROM people WHERE name='Cy'", [], |r| r.get(0)).unwrap();
        assert_eq!(id, "uuid-c");
    }

    #[test]
    fn refuses_to_run_with_foreign_keys_on() {
        let conn = Connection::open_in_memory().unwrap();
        dummy(&conn);
        conn.execute_batch("PRAGMA foreign_keys = ON").unwrap();
        assert!(rebuild_table(&conn, &spec()).is_err());
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM people"), 3); // untouched
    }

    #[test]
    fn row_count_mismatch_is_an_error() {
        let conn = Connection::open_in_memory().unwrap();
        dummy(&conn);
        conn.execute_batch(
            "PRAGMA foreign_keys = OFF;
             CREATE TABLE id_map(old_id INTEGER PRIMARY KEY, new_id TEXT NOT NULL);
             INSERT INTO id_map VALUES (1,'uuid-a');", // 2 and 3 missing -> inner join drops rows
        )
        .unwrap();
        let s = TableRebuild {
            copy: &[("id", "m.new_id"), ("name", "old.name")],
            joins_sql: "JOIN id_map m ON m.old_id = old.id",
            ..spec()
        };
        assert!(rebuild_table(&conn, &s).is_err());
    }

    #[test]
    fn rejects_bad_identifiers() {
        let conn = Connection::open_in_memory().unwrap();
        let s = TableRebuild { table: "people; DROP TABLE x", ..spec() };
        assert!(rebuild_table(&conn, &s).is_err());
        let s = TableRebuild { copy: &[("na me", "1")], ..spec() };
        assert!(rebuild_table(&conn, &s).is_err());
    }

    #[test]
    fn schema_edit_rebuild_keeps_rows_indexes_triggers_and_autoincrement() {
        let conn = Connection::open_in_memory().unwrap();
        dummy(&conn);
        conn.execute_batch("PRAGMA foreign_keys = OFF").unwrap();
        // highest id was used and deleted: the counter must survive the rebuild
        conn.execute("INSERT INTO people(name) VALUES ('Tmp')", []).unwrap(); // id 4
        conn.execute("DELETE FROM people WHERE id = 4", []).unwrap();
        conn.execute("DELETE FROM audit", []).unwrap();

        let copied = rebuild_with_edited_schema(&conn, "people", |sql| sql.replace("name TEXT NOT NULL", "name TEXT NOT NULL UNIQUE")).unwrap();
        assert_eq!(copied, 3);
        assert!(conn.execute("INSERT INTO people(name) VALUES ('Ann')", []).is_err(), "new UNIQUE constraint must apply");
        conn.execute("INSERT INTO people(name) VALUES ('Eve')", []).unwrap();
        assert_eq!(count(&conn, "SELECT id FROM people WHERE name='Eve'"), 5, "AUTOINCREMENT counter kept");
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sqlite_master WHERE name='idx_people_name'"), 1);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM audit"), 1, "trigger still fires");
    }

    #[test]
    fn schema_edit_that_changes_nothing_is_an_error() {
        let conn = Connection::open_in_memory().unwrap();
        dummy(&conn);
        conn.execute_batch("PRAGMA foreign_keys = OFF").unwrap();
        assert!(rebuild_with_edited_schema(&conn, "people", |sql| sql.replace("no such text", "x")).is_err());
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM people"), 3);
    }

    fn rebuild_as_migration(conn: &Connection) -> AppResult<()> {
        rebuild_table(conn, &spec()).map(|_| ())
    }

    fn rebuild_bad_expression(conn: &Connection) -> AppResult<()> {
        let s = TableRebuild { copy: &[("id", "old.no_such_column"), ("name", "old.name")], ..spec() };
        rebuild_table(conn, &s).map(|_| ())
    }

    #[test]
    fn works_inside_a_fk_off_migration_and_rolls_back_on_failure() {
        // success: FKs restored, child rows still valid
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON").unwrap();
        dummy(&conn);
        conn.execute("UPDATE pets SET owner_id = NULL", []).unwrap(); // children would not match 'p-1' etc.
        run_list(&conn, &[Migration::code("940_rebuild", rebuild_as_migration, true)]).unwrap();
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM people"), 3);
        assert_eq!(count(&conn, "PRAGMA foreign_keys"), 1);

        // failure: the old table is untouched
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON").unwrap();
        dummy(&conn);
        assert!(run_list(&conn, &[Migration::code("941_bad", rebuild_bad_expression, true)]).is_err());
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM people WHERE id = 1"), 1);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sqlite_master WHERE name = 'people_rebuild_new'"), 0);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM schema_migrations"), 0);
    }
}
