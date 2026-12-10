//! Code migrations that convert integer ids to UUIDs, one table at a time
//! (P1-10 onwards). Each runs as a `foreign_keys_off` migration, so a failure
//! rolls everything back and FK integrity is checked before it is recorded.

use super::rebuild::{index_and_trigger_sql, rebuild_table, rebuild_with_edited_schema, TableRebuild};
use crate::errors::AppResult;
use crate::ids::new_id;
use rusqlite::Connection;

/// Fallback id for rows inserted by raw SQL (tests, manual fixes): a random
/// UUIDv4-shaped string. The Rust services always set a UUIDv7 explicitly.
const DEFAULT_ID_SQL: &str = "(lower(hex(randomblob(4)))||'-'||lower(hex(randomblob(2)))||'-4'||substr(lower(hex(randomblob(2))),2)||'-'||substr('89ab',abs(random())%4+1,1)||substr(lower(hex(randomblob(2))),2)||'-'||lower(hex(randomblob(6))))";

/// 017: `waiters` gets a TEXT UUID primary key and the sync columns.
///
/// Temporary bridge (ended in 025, P1-47): `waiters.legacy_id` keeps the old
/// integer id, and `sales.waiter_id` (still an integer until 024) now
/// references `waiters(legacy_id)`. A trigger gives waiters created from now
/// on the next legacy id so sales keep working until `sales` is converted.
pub(crate) fn waiters_to_uuid(conn: &Connection) -> AppResult<()> {
    create_id_map(conn, "waiters", "waiter_id_map")?;

    // Keep whatever indexes/triggers exist on waiters today.
    let mut after_sql = index_and_trigger_sql(conn, "waiters")?;
    after_sql.push_str(&legacy_id_trigger_sql("waiters"));
    let columns_sql = format!(
        "id TEXT PRIMARY KEY NOT NULL DEFAULT {DEFAULT_ID_SQL},
         legacy_id INTEGER UNIQUE,
         full_name TEXT NOT NULL,
         phone TEXT,
         profile_photo TEXT,
         is_active INTEGER NOT NULL DEFAULT 1,
         created_at TEXT NOT NULL DEFAULT (datetime('now')),
         updated_at TEXT NOT NULL DEFAULT (datetime('now')),
         restaurant_id TEXT,
         device_id TEXT,
         deleted_at TEXT"
    );
    rebuild_table(
        conn,
        &TableRebuild {
            table: "waiters",
            columns_sql: &columns_sql,
            copy: &[
                ("id", "m.new_id"),
                ("legacy_id", "old.id"),
                ("full_name", "old.full_name"),
                ("phone", "old.phone"),
                ("profile_photo", "old.profile_photo"),
                ("is_active", "old.is_active"),
                ("created_at", "old.created_at"),
                ("updated_at", "old.updated_at"),
            ],
            joins_sql: "JOIN waiter_id_map m ON m.old_id = old.id",
            after_sql: &after_sql,
        },
    )?;
    conn.execute_batch("DROP TABLE waiter_id_map")?;

    // sales.waiter_id is still the old integer: point its foreign key at legacy_id.
    rebuild_with_edited_schema(conn, "sales", |sql| {
        sql.replace("REFERENCES waiters(id)", "REFERENCES waiters(legacy_id)")
    })?;
    Ok(())
}

/// Fills a temporary `<name>(old_id, new_id)` table with a fresh UUIDv7 for
/// every row of `table` (dropped by the caller once the rebuild is done).
fn create_id_map(conn: &Connection, table: &str, map: &str) -> AppResult<()> {
    conn.execute_batch(&format!(
        "DROP TABLE IF EXISTS {map};
         CREATE TABLE {map} (old_id INTEGER PRIMARY KEY, new_id TEXT NOT NULL UNIQUE);"
    ))?;
    let old_ids: Vec<i64> = {
        let mut stmt = conn.prepare(&format!("SELECT id FROM {table} ORDER BY id"))?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        rows.collect::<Result<_, _>>()?
    };
    for old in old_ids {
        conn.execute(&format!("INSERT INTO {map}(old_id, new_id) VALUES (?1, ?2)"), rusqlite::params![old, new_id()])?;
    }
    Ok(())
}

/// Temporary trigger that gives rows created after the conversion the next
/// `legacy_id`, so tables that still hold the old integer keep working.
fn legacy_id_trigger_sql(table: &str) -> String {
    format!(
        "CREATE TRIGGER trg_{table}_legacy_id AFTER INSERT ON {table} WHEN NEW.legacy_id IS NULL
         BEGIN
             UPDATE {table} SET legacy_id = (SELECT COALESCE(MAX(legacy_id), 0) + 1 FROM {table}) WHERE id = NEW.id;
         END;"
    )
}

/// 018: `categories` gets a TEXT UUID primary key and the sync columns.
///
/// Same temporary bridge as waiters (removed with the items conversion,
/// P1-21): `categories.legacy_id` keeps the old integer id and
/// `items.category_id` (still an integer) now references `categories(legacy_id)`.
///
/// The old column-level `UNIQUE` on `name` becomes a unique index over live
/// (not soft-deleted) rows, so a deleted category does not block its name.
pub(crate) fn categories_to_uuid(conn: &Connection) -> AppResult<()> {
    create_id_map(conn, "categories", "category_id_map")?;

    let mut after_sql = index_and_trigger_sql(conn, "categories")?;
    after_sql.push_str("CREATE UNIQUE INDEX uq_categories_name ON categories(name) WHERE deleted_at IS NULL;\n");
    after_sql.push_str(&legacy_id_trigger_sql("categories"));
    let columns_sql = format!(
        "id TEXT PRIMARY KEY NOT NULL DEFAULT {DEFAULT_ID_SQL},
         legacy_id INTEGER UNIQUE,
         name TEXT NOT NULL,
         description TEXT,
         created_at TEXT NOT NULL DEFAULT (datetime('now')),
         updated_at TEXT NOT NULL DEFAULT (datetime('now')),
         restaurant_id TEXT,
         device_id TEXT,
         deleted_at TEXT"
    );
    rebuild_table(
        conn,
        &TableRebuild {
            table: "categories",
            columns_sql: &columns_sql,
            copy: &[
                ("id", "m.new_id"),
                ("legacy_id", "old.id"),
                ("name", "old.name"),
                ("description", "old.description"),
                ("created_at", "old.created_at"),
                ("updated_at", "old.updated_at"),
            ],
            joins_sql: "JOIN category_id_map m ON m.old_id = old.id",
            after_sql: &after_sql,
        },
    )?;
    conn.execute_batch("DROP TABLE category_id_map")?;

    rebuild_with_edited_schema(conn, "items", |sql| {
        sql.replace("REFERENCES categories(id)", "REFERENCES categories(legacy_id)")
    })?;
    Ok(())
}

/// 019: `items` gets a TEXT UUID primary key and the sync columns.
///
/// - `items.category_id` becomes the category's UUID (remapped through
///   `categories.legacy_id`; an unknown/NULL category stays NULL) and now
///   references `categories(id)`. This ends the categories bridge from 018:
///   the `trg_categories_legacy_id` trigger is dropped (the `legacy_id`
///   column stays as a record of the old integer id).
/// - New temporary bridge (removed in P1-47) for `sale_items`: `items.legacy_id`
///   keeps the old integer id, and `sale_items.item_id` (still an integer until
///   `sale_items` is converted) now references `items(legacy_id)`. A trigger
///   gives items created from now on the next legacy id.
pub(crate) fn items_to_uuid(conn: &Connection) -> AppResult<()> {
    create_id_map(conn, "items", "item_id_map")?;

    let mut after_sql = index_and_trigger_sql(conn, "items")?;
    after_sql.push_str(&legacy_id_trigger_sql("items"));
    let columns_sql = format!(
        "id TEXT PRIMARY KEY NOT NULL DEFAULT {DEFAULT_ID_SQL},
         legacy_id INTEGER UNIQUE,
         category_id TEXT REFERENCES categories(id) ON DELETE SET NULL,
         name TEXT NOT NULL,
         type TEXT NOT NULL CHECK (type IN ('ready_made', 'cookable')),
         purchase_cost REAL,
         selling_price REAL NOT NULL,
         is_active INTEGER NOT NULL DEFAULT 1,
         created_at TEXT NOT NULL DEFAULT (datetime('now')),
         updated_at TEXT NOT NULL DEFAULT (datetime('now')),
         restaurant_id TEXT,
         device_id TEXT,
         deleted_at TEXT,
         CHECK (
             (type = 'ready_made' AND purchase_cost IS NOT NULL)
             OR
             (type = 'cookable' AND purchase_cost IS NULL)
         )"
    );
    rebuild_table(
        conn,
        &TableRebuild {
            table: "items",
            columns_sql: &columns_sql,
            copy: &[
                ("id", "m.new_id"),
                ("legacy_id", "old.id"),
                ("category_id", "c.id"),
                ("name", "old.name"),
                ("type", "old.type"),
                ("purchase_cost", "old.purchase_cost"),
                ("selling_price", "old.selling_price"),
                ("is_active", "old.is_active"),
                ("created_at", "old.created_at"),
                ("updated_at", "old.updated_at"),
            ],
            joins_sql: "JOIN item_id_map m ON m.old_id = old.id
                        LEFT JOIN categories c ON c.legacy_id = old.category_id",
            after_sql: &after_sql,
        },
    )?;
    conn.execute_batch("DROP TABLE item_id_map; DROP TRIGGER IF EXISTS trg_categories_legacy_id;")?;

    // sale_items.item_id is still the old integer: point its foreign key at legacy_id.
    rebuild_with_edited_schema(conn, "sale_items", |sql| {
        sql.replace("REFERENCES items(id)", "REFERENCES items(legacy_id)")
    })?;
    Ok(())
}

/// 020: `raw_materials` gets a TEXT UUID primary key and the sync columns.
///
/// Same temporary bridge as items (removed in P1-47):
/// `raw_materials.legacy_id` keeps the old integer id, and the two tables that
/// still hold it as an integer (`raw_material_purchases`, converted in P1-31, and
/// `raw_material_month_closing_lines`, P1-34) now reference
/// `raw_materials(legacy_id)`. A trigger gives materials created from now on the
/// next legacy id. The old column-level `UNIQUE` on `name` becomes a unique
/// index over live (not soft-deleted) rows.
pub(crate) fn raw_materials_to_uuid(conn: &Connection) -> AppResult<()> {
    create_id_map(conn, "raw_materials", "raw_material_id_map")?;

    let mut after_sql = index_and_trigger_sql(conn, "raw_materials")?;
    after_sql.push_str("CREATE UNIQUE INDEX uq_raw_materials_name ON raw_materials(name) WHERE deleted_at IS NULL;\n");
    after_sql.push_str(&legacy_id_trigger_sql("raw_materials"));
    let columns_sql = format!(
        "id TEXT PRIMARY KEY NOT NULL DEFAULT {DEFAULT_ID_SQL},
         legacy_id INTEGER UNIQUE,
         name TEXT NOT NULL,
         unit TEXT NOT NULL DEFAULT 'unit',
         is_active INTEGER NOT NULL DEFAULT 1,
         created_at TEXT NOT NULL DEFAULT (datetime('now')),
         updated_at TEXT NOT NULL DEFAULT (datetime('now')),
         restaurant_id TEXT,
         device_id TEXT,
         deleted_at TEXT"
    );
    rebuild_table(
        conn,
        &TableRebuild {
            table: "raw_materials",
            columns_sql: &columns_sql,
            copy: &[
                ("id", "m.new_id"),
                ("legacy_id", "old.id"),
                ("name", "old.name"),
                ("unit", "old.unit"),
                ("is_active", "old.is_active"),
                ("created_at", "old.created_at"),
                ("updated_at", "old.updated_at"),
            ],
            joins_sql: "JOIN raw_material_id_map m ON m.old_id = old.id",
            after_sql: &after_sql,
        },
    )?;
    conn.execute_batch("DROP TABLE raw_material_id_map")?;

    for table in ["raw_material_purchases", "raw_material_month_closing_lines"] {
        rebuild_with_edited_schema(conn, table, |sql| {
            sql.replace("REFERENCES raw_materials(id)", "REFERENCES raw_materials(legacy_id)")
        })?;
    }
    Ok(())
}

/// 021: `raw_material_purchases` gets a TEXT UUID primary key, a UUID
/// `raw_material_id` (remapped through `raw_materials.legacy_id`) and the sync
/// columns.
///
/// This ENDS the raw-materials bridge for purchases: nothing references a
/// purchase by id, so no `legacy_id` is kept on it. The indexes, the
/// `updated_at` trigger and the closed-month guard triggers from migration 012
/// are recreated from the old table's own SQL, so they cannot drift.
/// `raw_material_month_closing_lines` still holds the old integer material id
/// (bridge, removed with P1-34/P1-47), so month-closing code must reach
/// purchases through `raw_materials.id` and lines through `raw_materials.legacy_id`.
///
/// A purchase whose material cannot be found makes the inner join drop a row;
/// `rebuild_table` notices the row-count change and the migration rolls back.
pub(crate) fn raw_material_purchases_to_uuid(conn: &Connection) -> AppResult<()> {
    create_id_map(conn, "raw_material_purchases", "purchase_id_map")?;

    let after_sql = index_and_trigger_sql(conn, "raw_material_purchases")?;
    let columns_sql = format!(
        "id TEXT PRIMARY KEY NOT NULL DEFAULT {DEFAULT_ID_SQL},
         raw_material_id TEXT NOT NULL REFERENCES raw_materials(id) ON DELETE RESTRICT,
         quantity REAL NOT NULL CHECK (quantity > 0),
         unit_cost REAL NOT NULL CHECK (unit_cost >= 0),
         total_cost REAL NOT NULL,
         supplier TEXT,
         purchase_date TEXT NOT NULL DEFAULT (datetime('now')),
         note TEXT,
         created_at TEXT NOT NULL DEFAULT (datetime('now')),
         updated_at TEXT NOT NULL DEFAULT (datetime('now')),
         restaurant_id TEXT,
         device_id TEXT,
         deleted_at TEXT"
    );
    rebuild_table(
        conn,
        &TableRebuild {
            table: "raw_material_purchases",
            columns_sql: &columns_sql,
            copy: &[
                ("id", "pm.new_id"),
                ("raw_material_id", "rm.id"),
                ("quantity", "old.quantity"),
                ("unit_cost", "old.unit_cost"),
                ("total_cost", "old.total_cost"),
                ("supplier", "old.supplier"),
                ("purchase_date", "old.purchase_date"),
                ("note", "old.note"),
                ("created_at", "old.created_at"),
                ("updated_at", "old.updated_at"),
            ],
            joins_sql: "JOIN purchase_id_map pm ON pm.old_id = old.id
                        JOIN raw_materials rm ON rm.legacy_id = old.raw_material_id",
            after_sql: &after_sql,
        },
    )?;
    conn.execute_batch("DROP TABLE purchase_id_map")?;
    Ok(())
}

/// 022: the three month-closing tables get TEXT UUID primary keys and the sync
/// columns: `raw_material_month_closings`, `raw_material_month_closing_lines`
/// and `raw_material_closing_audit`.
///
/// - `lines.closing_id` and `audit.closing_id` become the closing's UUID.
/// - `lines.raw_material_id` becomes the material's UUID (remapped through
///   `raw_materials.legacy_id`) and references `raw_materials(id)`. This ENDS
///   the raw-materials bridge: the `trg_raw_materials_legacy_id` trigger is
///   dropped (the `legacy_id` column stays as a record of the old integer id).
/// - No `legacy_id` is kept on the closing tables: nothing outside them
///   references a closing, line or audit row by id.
/// - The guard triggers from 012/013 live on other tables and only look at
///   `raw_material_month_closings` by name, so they keep working. Indexes and
///   triggers that sit on the three tables themselves are recreated from the
///   old tables' own SQL.
///
/// The three tables are rebuilt parent first; `closing_id` is remapped through
/// temporary id maps, which are dropped at the end. A line or audit row whose
/// closing/material is missing makes the inner join drop a row, and
/// `rebuild_table` rolls the migration back.
pub(crate) fn month_closings_to_uuid(conn: &Connection) -> AppResult<()> {
    create_id_map(conn, "raw_material_month_closings", "closing_id_map")?;
    create_id_map(conn, "raw_material_month_closing_lines", "closing_line_id_map")?;
    create_id_map(conn, "raw_material_closing_audit", "closing_audit_id_map")?;

    let closings_after = index_and_trigger_sql(conn, "raw_material_month_closings")?;
    let lines_after = index_and_trigger_sql(conn, "raw_material_month_closing_lines")?;
    let audit_after = index_and_trigger_sql(conn, "raw_material_closing_audit")?;

    let closings_columns = format!(
        "id TEXT PRIMARY KEY NOT NULL DEFAULT {DEFAULT_ID_SQL},
         period_month TEXT NOT NULL UNIQUE
             CHECK (length(period_month) = 10 AND period_month GLOB '[0-9][0-9][0-9][0-9]-[0-9][0-9]-01'
                    AND substr(period_month, 6, 2) BETWEEN '01' AND '12'),
         status TEXT NOT NULL DEFAULT 'draft' CHECK (status IN ('draft','closed')),
         created_at TEXT NOT NULL DEFAULT (datetime('now')),
         updated_at TEXT NOT NULL DEFAULT (datetime('now')),
         closed_at TEXT,
         restaurant_id TEXT,
         device_id TEXT,
         deleted_at TEXT,
         CHECK ((status = 'draft' AND closed_at IS NULL)
             OR (status = 'closed' AND closed_at IS NOT NULL))"
    );
    rebuild_table(
        conn,
        &TableRebuild {
            table: "raw_material_month_closings",
            columns_sql: &closings_columns,
            copy: &[
                ("id", "m.new_id"),
                ("period_month", "old.period_month"),
                ("status", "old.status"),
                ("created_at", "old.created_at"),
                ("updated_at", "old.updated_at"),
                ("closed_at", "old.closed_at"),
            ],
            joins_sql: "JOIN closing_id_map m ON m.old_id = old.id",
            after_sql: &closings_after,
        },
    )?;

    let lines_columns = format!(
        "id TEXT PRIMARY KEY NOT NULL DEFAULT {DEFAULT_ID_SQL},
         closing_id TEXT NOT NULL REFERENCES raw_material_month_closings(id) ON DELETE CASCADE,
         raw_material_id TEXT NOT NULL REFERENCES raw_materials(id) ON DELETE RESTRICT,
         opening_quantity REAL NOT NULL DEFAULT 0 CHECK (opening_quantity >= 0),
         opening_value REAL NOT NULL DEFAULT 0 CHECK (opening_value >= 0),
         purchased_quantity REAL NOT NULL DEFAULT 0 CHECK (purchased_quantity >= 0),
         purchased_value REAL NOT NULL DEFAULT 0 CHECK (purchased_value >= 0),
         remaining_quantity REAL CHECK (remaining_quantity IS NULL OR remaining_quantity >= 0),
         closing_value REAL CHECK (closing_value IS NULL OR closing_value >= 0),
         restaurant_id TEXT,
         device_id TEXT,
         deleted_at TEXT,
         UNIQUE(closing_id, raw_material_id),
         CHECK (remaining_quantity IS NULL OR remaining_quantity <= opening_quantity + purchased_quantity + 0.000001),
         CHECK ((remaining_quantity IS NULL AND closing_value IS NULL)
             OR (remaining_quantity IS NOT NULL AND closing_value IS NOT NULL))"
    );
    rebuild_table(
        conn,
        &TableRebuild {
            table: "raw_material_month_closing_lines",
            columns_sql: &lines_columns,
            copy: &[
                ("id", "lm.new_id"),
                ("closing_id", "cm.new_id"),
                ("raw_material_id", "rm.id"),
                ("opening_quantity", "old.opening_quantity"),
                ("opening_value", "old.opening_value"),
                ("purchased_quantity", "old.purchased_quantity"),
                ("purchased_value", "old.purchased_value"),
                ("remaining_quantity", "old.remaining_quantity"),
                ("closing_value", "old.closing_value"),
            ],
            joins_sql: "JOIN closing_line_id_map lm ON lm.old_id = old.id
                        JOIN closing_id_map cm ON cm.old_id = old.closing_id
                        JOIN raw_materials rm ON rm.legacy_id = old.raw_material_id",
            after_sql: &lines_after,
        },
    )?;

    let audit_columns = format!(
        "id TEXT PRIMARY KEY NOT NULL DEFAULT {DEFAULT_ID_SQL},
         closing_id TEXT NOT NULL REFERENCES raw_material_month_closings(id) ON DELETE RESTRICT,
         action TEXT NOT NULL CHECK (action IN ('reopen')),
         reason TEXT NOT NULL CHECK (length(trim(reason)) >= 5),
         recorded_at TEXT NOT NULL DEFAULT (datetime('now')),
         restaurant_id TEXT,
         device_id TEXT,
         deleted_at TEXT"
    );
    rebuild_table(
        conn,
        &TableRebuild {
            table: "raw_material_closing_audit",
            columns_sql: &audit_columns,
            copy: &[
                ("id", "am.new_id"),
                ("closing_id", "cm.new_id"),
                ("action", "old.action"),
                ("reason", "old.reason"),
                ("recorded_at", "old.recorded_at"),
            ],
            joins_sql: "JOIN closing_audit_id_map am ON am.old_id = old.id
                        JOIN closing_id_map cm ON cm.old_id = old.closing_id",
            after_sql: &audit_after,
        },
    )?;

    conn.execute_batch(
        "DROP TABLE closing_id_map;
         DROP TABLE closing_line_id_map;
         DROP TABLE closing_audit_id_map;
         DROP TRIGGER IF EXISTS trg_raw_materials_legacy_id;",
    )?;
    Ok(())
}

/// 023: `expenses` gets a TEXT UUID primary key and the sync columns.
///
/// Nothing references an expense by id, so no `legacy_id` is kept. The indexes,
/// the `updated_at` trigger and the closed-month guard triggers from migration
/// 013 are recreated from the old table's own SQL, so they cannot drift.
pub(crate) fn expenses_to_uuid(conn: &Connection) -> AppResult<()> {
    create_id_map(conn, "expenses", "expense_id_map")?;

    let after_sql = index_and_trigger_sql(conn, "expenses")?;
    let columns_sql = format!(
        "id TEXT PRIMARY KEY NOT NULL DEFAULT {DEFAULT_ID_SQL},
         category TEXT NOT NULL,
         description TEXT,
         amount REAL NOT NULL CHECK (amount > 0),
         expense_date TEXT NOT NULL DEFAULT (datetime('now')),
         note TEXT,
         created_at TEXT NOT NULL DEFAULT (datetime('now')),
         updated_at TEXT NOT NULL DEFAULT (datetime('now')),
         restaurant_id TEXT,
         device_id TEXT,
         deleted_at TEXT"
    );
    rebuild_table(
        conn,
        &TableRebuild {
            table: "expenses",
            columns_sql: &columns_sql,
            copy: &[
                ("id", "m.new_id"),
                ("category", "old.category"),
                ("description", "old.description"),
                ("amount", "old.amount"),
                ("expense_date", "old.expense_date"),
                ("note", "old.note"),
                ("created_at", "old.created_at"),
                ("updated_at", "old.updated_at"),
            ],
            joins_sql: "JOIN expense_id_map m ON m.old_id = old.id",
            after_sql: &after_sql,
        },
    )?;
    conn.execute_batch("DROP TABLE expense_id_map")?;
    Ok(())
}

/// 024: `sales` gets a TEXT UUID primary key and the sync columns.
///
/// - `waiter_id` becomes the waiter's UUID (remapped through
///   `waiters.legacy_id`) and references `waiters(id)`. This is the last user
///   of the waiters bridge; its trigger is dropped in 025 (P1-47) and the
///   `waiters.legacy_id` column stays as a record of the old integer id.
/// - `user_id` stays the old INTEGER and keeps referencing `users(id)`:
///   `users` is only converted in P1-48, which remaps `sales.user_id` then.
/// - `is_reversed` / `reversed_at` (009) are kept as they are; `is_settled`,
///   `settled_at`, totals, `payment_method`, `note` and both timestamps are
///   copied unchanged.
/// - Temporary bridge (removed in P1-41): `sales.legacy_id` keeps the old
///   integer id, and `sale_items.sale_id` (still an integer until P1-41) now
///   references `sales(legacy_id)`. A trigger gives sales created from now on
///   the next legacy id.
/// - The updated_at trigger, the three closed-month guard triggers from 013 and
///   the four indexes on `sales` are recreated from the old table's own SQL.
///
/// A sale whose waiter is missing makes the inner join drop a row, and
/// `rebuild_table` rolls the migration back.
pub(crate) fn sales_to_uuid(conn: &Connection) -> AppResult<()> {
    create_id_map(conn, "sales", "sale_id_map")?;

    let mut after_sql = index_and_trigger_sql(conn, "sales")?;
    after_sql.push_str(&legacy_id_trigger_sql("sales"));
    let columns_sql = format!(
        "id TEXT PRIMARY KEY NOT NULL DEFAULT {DEFAULT_ID_SQL},
         legacy_id INTEGER UNIQUE,
         waiter_id TEXT NOT NULL REFERENCES waiters(id) ON DELETE RESTRICT,
         user_id INTEGER REFERENCES users(id) ON DELETE SET NULL,
         total_quantity INTEGER NOT NULL DEFAULT 0,
         total_amount REAL NOT NULL DEFAULT 0,
         total_cost REAL NOT NULL DEFAULT 0,
         total_profit REAL NOT NULL DEFAULT 0,
         payment_method TEXT NOT NULL DEFAULT 'cash' CHECK (payment_method IN ('cash', 'card', 'other')),
         is_settled INTEGER NOT NULL DEFAULT 0,
         settled_at TEXT,
         note TEXT,
         created_at TEXT NOT NULL DEFAULT (datetime('now')),
         updated_at TEXT NOT NULL DEFAULT (datetime('now')),
         is_reversed INTEGER NOT NULL DEFAULT 0,
         reversed_at TEXT,
         restaurant_id TEXT,
         device_id TEXT,
         deleted_at TEXT"
    );
    rebuild_table(
        conn,
        &TableRebuild {
            table: "sales",
            columns_sql: &columns_sql,
            copy: &[
                ("id", "m.new_id"),
                ("legacy_id", "old.id"),
                ("waiter_id", "w.id"),
                ("user_id", "old.user_id"),
                ("total_quantity", "old.total_quantity"),
                ("total_amount", "old.total_amount"),
                ("total_cost", "old.total_cost"),
                ("total_profit", "old.total_profit"),
                ("payment_method", "old.payment_method"),
                ("is_settled", "old.is_settled"),
                ("settled_at", "old.settled_at"),
                ("note", "old.note"),
                ("created_at", "old.created_at"),
                ("updated_at", "old.updated_at"),
                ("is_reversed", "old.is_reversed"),
                ("reversed_at", "old.reversed_at"),
            ],
            joins_sql: "JOIN sale_id_map m ON m.old_id = old.id
                        JOIN waiters w ON w.legacy_id = old.waiter_id",
            after_sql: &after_sql,
        },
    )?;
    conn.execute_batch("DROP TABLE sale_id_map")?;

    // sale_items.sale_id is still the old integer: point its foreign key at legacy_id.
    rebuild_with_edited_schema(conn, "sale_items", |sql| {
        sql.replace("REFERENCES sales(id)", "REFERENCES sales(legacy_id)")
    })?;
    Ok(())
}

/// 025: `sale_items` gets a TEXT UUID primary key and the sync columns.
///
/// - `sale_id` becomes the sale's UUID (remapped through `sales.legacy_id`) and
///   references `sales(id) ON DELETE CASCADE`.
/// - `item_id` becomes the item's UUID (remapped through `items.legacy_id`) and
///   references `items(id) ON DELETE RESTRICT`.
/// - This ENDS the sales and items bridges: `trg_sales_legacy_id` and
///   `trg_items_legacy_id` are dropped (the `legacy_id` columns stay as a record
///   of the old integer ids, so new rows get NULL there).
/// - P1-47: also drops `trg_waiters_legacy_id` (nothing reads `waiters.legacy_id`
///   any more once sales hold waiter UUIDs). After 025 no bridge trigger is left;
///   the `legacy_id` columns are only a record of the old integer ids.
/// - No `legacy_id` on `sale_items`: nothing references a line by id.
/// - Snapshot columns, CHECKs and the two indexes are kept.
///
/// A line whose sale or item is missing makes the inner join drop a row, and
/// `rebuild_table` rolls the migration back.
pub(crate) fn sale_items_to_uuid(conn: &Connection) -> AppResult<()> {
    create_id_map(conn, "sale_items", "sale_item_id_map")?;

    let after_sql = index_and_trigger_sql(conn, "sale_items")?;
    let columns_sql = format!(
        "id TEXT PRIMARY KEY NOT NULL DEFAULT {DEFAULT_ID_SQL},
         sale_id TEXT NOT NULL REFERENCES sales(id) ON DELETE CASCADE,
         item_id TEXT NOT NULL REFERENCES items(id) ON DELETE RESTRICT,
         item_name TEXT NOT NULL,
         item_type TEXT NOT NULL CHECK (item_type IN ('ready_made', 'cookable')),
         quantity INTEGER NOT NULL CHECK (quantity > 0),
         unit_price REAL NOT NULL,
         unit_cost REAL,
         line_total REAL NOT NULL,
         line_cost REAL NOT NULL DEFAULT 0,
         created_at TEXT NOT NULL DEFAULT (datetime('now')),
         restaurant_id TEXT,
         device_id TEXT,
         deleted_at TEXT"
    );
    rebuild_table(
        conn,
        &TableRebuild {
            table: "sale_items",
            columns_sql: &columns_sql,
            copy: &[
                ("id", "m.new_id"),
                ("sale_id", "s.id"),
                ("item_id", "i.id"),
                ("item_name", "old.item_name"),
                ("item_type", "old.item_type"),
                ("quantity", "old.quantity"),
                ("unit_price", "old.unit_price"),
                ("unit_cost", "old.unit_cost"),
                ("line_total", "old.line_total"),
                ("line_cost", "old.line_cost"),
                ("created_at", "old.created_at"),
            ],
            joins_sql: "JOIN sale_item_id_map m ON m.old_id = old.id
                        JOIN sales s ON s.legacy_id = old.sale_id
                        JOIN items i ON i.legacy_id = old.item_id",
            after_sql: &after_sql,
        },
    )?;
    conn.execute_batch(
        "DROP TABLE sale_item_id_map;
         DROP TRIGGER IF EXISTS trg_sales_legacy_id;
         DROP TRIGGER IF EXISTS trg_items_legacy_id;
         DROP TRIGGER IF EXISTS trg_waiters_legacy_id;",
    )?;
    Ok(())
}

/// 026: `users` gets a TEXT UUID primary key and the sync columns, and
/// `sales.user_id` is remapped to that UUID.
///
/// - The old integer id is kept in `users.legacy_id` as a record only.
/// - Usernames are unique among live (not soft-deleted) rows.
/// - `sales` is rebuilt rather than UPDATEd, so no sales trigger fires and
///   `updated_at` and closed months are left untouched.
pub(crate) fn users_to_uuid(conn: &Connection) -> AppResult<()> {
    let orphans: i64 = conn.query_row(
        "SELECT COUNT(*) FROM sales WHERE user_id IS NOT NULL AND user_id NOT IN (SELECT id FROM users)",
        [],
        |r| r.get(0),
    )?;
    if orphans > 0 {
        return Err(crate::errors::AppError::Internal(format!("{orphans} sales reference a missing user")));
    }
    create_id_map(conn, "users", "user_id_map")?;

    let mut after_sql = index_and_trigger_sql(conn, "users")?;
    after_sql.push_str("CREATE UNIQUE INDEX idx_users_username_live ON users(username) WHERE deleted_at IS NULL;");
    let columns_sql = format!(
        "id TEXT PRIMARY KEY NOT NULL DEFAULT {DEFAULT_ID_SQL},
         legacy_id INTEGER UNIQUE,
         username TEXT NOT NULL,
         password_hash TEXT NOT NULL,
         full_name TEXT NOT NULL,
         role TEXT NOT NULL DEFAULT 'admin' CHECK (role IN ('admin', 'staff')),
         is_active INTEGER NOT NULL DEFAULT 1,
         created_at TEXT NOT NULL DEFAULT (datetime('now')),
         updated_at TEXT NOT NULL DEFAULT (datetime('now')),
         failed_login_attempts INTEGER NOT NULL DEFAULT 0,
         locked_until TEXT,
         restaurant_id TEXT,
         device_id TEXT,
         deleted_at TEXT"
    );
    rebuild_table(
        conn,
        &TableRebuild {
            table: "users",
            columns_sql: &columns_sql,
            copy: &[
                ("id", "m.new_id"),
                ("legacy_id", "old.id"),
                ("username", "old.username"),
                ("password_hash", "old.password_hash"),
                ("full_name", "old.full_name"),
                ("role", "old.role"),
                ("is_active", "old.is_active"),
                ("created_at", "old.created_at"),
                ("updated_at", "old.updated_at"),
                ("failed_login_attempts", "old.failed_login_attempts"),
                ("locked_until", "old.locked_until"),
            ],
            joins_sql: "JOIN user_id_map m ON m.old_id = old.id",
            after_sql: &after_sql,
        },
    )?;
    conn.execute_batch("DROP TABLE user_id_map")?;

    let create_sql: String =
        conn.query_row("SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'sales'", [], |r| r.get(0))?;
    let edited = create_sql.replace("user_id INTEGER REFERENCES users", "user_id TEXT REFERENCES users");
    let (Some(open), Some(close)) = (edited.find('('), edited.rfind(')')) else {
        return Err(crate::errors::AppError::Internal("cannot read the sales schema".into()));
    };
    if edited == create_sql {
        return Err(crate::errors::AppError::Internal("sales.user_id definition not found".into()));
    }
    let names: Vec<String> = {
        let mut stmt = conn.prepare("SELECT name FROM pragma_table_info('sales') ORDER BY cid")?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        rows.collect::<Result<_, _>>()?
    };
    let exprs: Vec<String> = names
        .iter()
        .map(|n| match n.as_str() {
            "user_id" => "(SELECT u.id FROM users u WHERE u.legacy_id = old.user_id)".to_string(),
            _ => format!("old.\"{n}\""),
        })
        .collect();
    let copy: Vec<(&str, &str)> = names.iter().map(String::as_str).zip(exprs.iter().map(String::as_str)).collect();
    let after_sql = index_and_trigger_sql(conn, "sales")?;
    rebuild_table(
        conn,
        &TableRebuild { table: "sales", columns_sql: &edited[open + 1..close], copy: &copy, joins_sql: "", after_sql: &after_sql },
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::migrations::{run_list, MIGRATIONS};

    fn count(conn: &Connection, sql: &str) -> i64 {
        conn.query_row(sql, [], |r| r.get(0)).unwrap()
    }

    /// Runs every real migration that comes before `name`.
    fn run_before(conn: &Connection, name: &str) {
        let idx = MIGRATIONS.iter().position(|m| m.name == name).expect("migration is registered");
        run_list(conn, &MIGRATIONS[..idx]).unwrap();
    }

    fn fresh_before(name: &str) -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON").unwrap();
        run_before(&conn, name);
        conn
    }

    fn migrated_with_data() -> Connection {
        let conn = fresh_before("017_waiters_uuid");
        conn.execute_batch(
            "INSERT INTO waiters(full_name, phone, is_active) VALUES ('Ann','111',1),('Bob',NULL,0),('Cy','333',1);
             DELETE FROM waiters WHERE id = 2; -- leave a gap in the old ids
             INSERT INTO waiters(full_name) VALUES ('Dee');
             INSERT INTO sales(waiter_id,total_amount,total_cost,created_at) VALUES (1,100,20,'2025-10-05 00:00:00'),(3,50,10,'2025-10-06 00:00:00'),(4,70,5,'2025-10-07 00:00:00');
             DELETE FROM sales WHERE id = 3;",
        )
        .unwrap();
        run_list(&conn, &MIGRATIONS[..=position("017_waiters_uuid")]).unwrap();
        conn
    }

    fn position(name: &str) -> usize {
        MIGRATIONS.iter().position(|m| m.name == name).unwrap()
    }

    #[test]
    fn row_count_equal_and_ids_are_uuids() {
        let conn = migrated_with_data();
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM waiters"), 3);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM waiters WHERE length(id) = 36"), 3);
        assert_eq!(count(&conn, "SELECT COUNT(DISTINCT id) FROM waiters"), 3);
        let ty: String = conn.query_row("SELECT type FROM pragma_table_info('waiters') WHERE name='id'", [], |r| r.get(0)).unwrap();
        assert_eq!(ty, "TEXT");
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sqlite_master WHERE name = 'waiter_id_map'"), 0);
    }

    #[test]
    fn data_is_preserved_and_old_ids_kept_in_legacy_id() {
        let conn = migrated_with_data();
        let (legacy, phone, active): (i64, Option<String>, i64) = conn
            .query_row("SELECT legacy_id, phone, is_active FROM waiters WHERE full_name='Cy'", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap();
        assert_eq!((legacy, phone.as_deref(), active), (3, Some("333"), 1));
        assert_eq!(count(&conn, "SELECT legacy_id FROM waiters WHERE full_name='Dee'"), 4);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM waiters WHERE deleted_at IS NOT NULL"), 0);
    }

    #[test]
    fn sales_still_link_to_their_waiters_and_foreign_keys_are_valid() {
        let conn = migrated_with_data();
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM pragma_foreign_key_check"), 0);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sales"), 2);
        let name: String = conn
            .query_row("SELECT w.full_name FROM sales s JOIN waiters w ON w.legacy_id = s.waiter_id WHERE s.id = 2", [], |r| r.get(0))
            .unwrap();
        assert_eq!(name, "Cy");
        // totals unchanged
        assert_eq!(count(&conn, "SELECT CAST(SUM(total_amount) AS INTEGER) FROM sales"), 150);
        // sales FK still enforced, and now on legacy_id
        assert!(conn.execute("INSERT INTO sales(waiter_id,total_amount) VALUES (999,1)", []).is_err());
        // RESTRICT: a waiter with sales cannot be deleted
        assert!(conn.execute("DELETE FROM waiters WHERE full_name='Ann'", []).is_err());
    }

    #[test]
    fn sales_triggers_indexes_and_autoincrement_survive() {
        let conn = migrated_with_data();
        for name in ["trg_sales_updated_at", "trg_closed_month_sale_insert", "trg_closed_month_sale_financial_update", "trg_closed_month_sale_delete", "idx_sales_waiter", "idx_sales_created_at", "idx_sales_settled"] {
            assert_eq!(count(&conn, &format!("SELECT COUNT(*) FROM sqlite_master WHERE name = '{name}'")), 1, "{name} missing");
        }
        conn.execute("INSERT INTO sales(waiter_id,total_amount,total_cost,created_at) VALUES (1,10,1,'2025-11-01 00:00:00')", []).unwrap();
        assert_eq!(count(&conn, "SELECT MAX(id) FROM sales"), 4, "id 3 was used and deleted; must not be reused");
        // closed-month guard still works
        conn.execute("INSERT INTO raw_material_month_closings(period_month,status,closed_at) VALUES('2025-10-01','closed',datetime('now'))", []).unwrap();
        assert!(conn.execute("UPDATE sales SET total_amount = 101 WHERE id = 1", []).is_err());
    }

    #[test]
    fn new_waiters_get_a_uuid_and_the_next_legacy_id() {
        let conn = migrated_with_data();
        conn.execute("INSERT INTO waiters(id, full_name) VALUES ('0190-explicit', 'Eve')", []).unwrap();
        conn.execute("INSERT INTO waiters(full_name) VALUES ('Fay')", []).unwrap(); // raw insert: default id
        assert_eq!(count(&conn, "SELECT legacy_id FROM waiters WHERE full_name='Eve'"), 5);
        assert_eq!(count(&conn, "SELECT legacy_id FROM waiters WHERE full_name='Fay'"), 6);
        assert_eq!(count(&conn, "SELECT length(id) FROM waiters WHERE full_name='Fay'"), 36);
        // a sale for the new waiter works through legacy_id
        conn.execute("INSERT INTO sales(waiter_id,total_amount) VALUES (5,1)", []).unwrap();
    }

    #[test]
    fn existing_waiter_index_is_kept() {
        let conn = migrated_with_data();
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sqlite_master WHERE name = 'idx_waiters_active'"), 1);
    }

    #[test]
    fn empty_waiters_table_migrates() {
        let conn = fresh_before("017_waiters_uuid");
        run_list(&conn, &MIGRATIONS[..=position("017_waiters_uuid")]).unwrap();
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM waiters"), 0);
    }

    #[test]
    fn full_migration_list_includes_017_and_is_idempotent() {
        assert!(MIGRATIONS.iter().any(|m| m.name == "017_waiters_uuid"));
        assert!(MIGRATIONS.iter().any(|m| m.name == "018_categories_uuid"));
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON").unwrap();
        crate::database::migrations::run(&conn).unwrap();
        crate::database::migrations::run(&conn).unwrap();
        assert_eq!(count(&conn, "PRAGMA foreign_keys"), 1);
    }

    // ---- 018 categories ----

    fn categories_migrated_with_data() -> Connection {
        let conn = fresh_before("018_categories_uuid");
        conn.execute_batch(
            "INSERT INTO categories(name, description) VALUES ('Drinks','Cold'),('Grills',NULL),('Desserts','Sweet');
             DELETE FROM categories WHERE id = 2; -- gap in old ids
             INSERT INTO categories(name) VALUES ('Salads');
             INSERT INTO items(category_id,name,type,purchase_cost,selling_price) VALUES
               (1,'Cola','ready_made',0.5,2.0),(3,'Cake','cookable',NULL,4.0),(4,'Greek','cookable',NULL,5.0),(NULL,'Water','ready_made',0.1,1.0),(NULL,'Tmp','ready_made',0.1,1.0);
             DELETE FROM items WHERE name = 'Tmp'; -- highest item id (5) used and deleted"
        )
        .unwrap();
        run_list(&conn, &MIGRATIONS[..=position("018_categories_uuid")]).unwrap();
        conn
    }

    #[test]
    fn categories_rows_become_uuids_and_keep_their_data() {
        let conn = categories_migrated_with_data();
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM categories"), 3);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM categories WHERE length(id) = 36"), 3);
        assert_eq!(count(&conn, "SELECT COUNT(DISTINCT id) FROM categories"), 3);
        let (legacy, desc): (i64, Option<String>) = conn
            .query_row("SELECT legacy_id, description FROM categories WHERE name='Desserts'", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        assert_eq!((legacy, desc.as_deref()), (3, Some("Sweet")));
        assert_eq!(count(&conn, "SELECT legacy_id FROM categories WHERE name='Salads'"), 4);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sqlite_master WHERE name = 'category_id_map'"), 0);
    }

    #[test]
    fn items_still_link_to_categories_and_foreign_keys_are_valid() {
        let conn = categories_migrated_with_data();
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM pragma_foreign_key_check"), 0);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM items"), 4);
        let name: String = conn
            .query_row("SELECT c.name FROM items i JOIN categories c ON c.legacy_id = i.category_id WHERE i.name='Cake'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(name, "Desserts");
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM items WHERE category_id IS NULL"), 1);
        // items FK is enforced against legacy_id
        assert!(conn.execute("INSERT INTO items(category_id,name,type,purchase_cost,selling_price) VALUES (999,'X','ready_made',1,1)", []).is_err());
        // ON DELETE SET NULL still applies
        conn.execute("DELETE FROM categories WHERE name = 'Drinks'", []).unwrap();
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM items WHERE name='Cola' AND category_id IS NULL"), 1);
    }

    #[test]
    fn items_keep_checks_indexes_and_autoincrement_after_the_rebuild() {
        let conn = categories_migrated_with_data();
        for name in ["idx_items_category", "idx_items_type"] {
            assert_eq!(count(&conn, &format!("SELECT COUNT(*) FROM sqlite_master WHERE name = '{name}'")), 1, "{name} missing");
        }
        // CHECK (ready_made needs a cost) survives
        assert!(conn.execute("INSERT INTO items(name,type,purchase_cost,selling_price) VALUES ('Bad','ready_made',NULL,1)", []).is_err());
        conn.execute("INSERT INTO items(name,type,purchase_cost,selling_price) VALUES ('New','ready_made',1,1)", []).unwrap();
        assert_eq!(count(&conn, "SELECT id FROM items WHERE name='New'"), 6, "item id 5 was used and deleted; counter must not go back");
    }

    #[test]
    fn category_names_are_unique_among_live_rows_only() {
        let conn = categories_migrated_with_data();
        assert!(conn.execute("INSERT INTO categories(name) VALUES ('Drinks')", []).is_err());
        conn.execute("UPDATE categories SET deleted_at = datetime('now') WHERE name = 'Drinks'", []).unwrap();
        conn.execute("INSERT INTO categories(name) VALUES ('Drinks')", []).unwrap(); // allowed again
    }

    #[test]
    fn new_categories_get_a_uuid_and_the_next_legacy_id() {
        let conn = categories_migrated_with_data();
        conn.execute("INSERT INTO categories(id, name) VALUES ('explicit-id', 'Soups')", []).unwrap();
        conn.execute("INSERT INTO categories(name) VALUES ('Snacks')", []).unwrap();
        assert_eq!(count(&conn, "SELECT legacy_id FROM categories WHERE name='Soups'"), 5);
        assert_eq!(count(&conn, "SELECT legacy_id FROM categories WHERE name='Snacks'"), 6);
        assert_eq!(count(&conn, "SELECT length(id) FROM categories WHERE name='Snacks'"), 36);
        conn.execute("INSERT INTO items(category_id,name,type,purchase_cost,selling_price) VALUES (5,'Tomato','cookable',NULL,3)", []).unwrap();
    }

    #[test]
    fn empty_categories_table_migrates() {
        let conn = fresh_before("018_categories_uuid");
        run_list(&conn, &MIGRATIONS[..=position("018_categories_uuid")]).unwrap();
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM categories"), 0);
    }

    // ---- 019 items ----

    fn items_migrated_with_data() -> Connection {
        let conn = fresh_before("019_items_uuid");
        // (the test connection has no triggers from 017/018 getting in the way: they ran already)
        conn.execute_batch(
            "INSERT INTO categories(name) VALUES ('Drinks'),('Grills');
             INSERT INTO items(category_id,name,type,purchase_cost,selling_price,is_active) VALUES
               (1,'Cola','ready_made',0.5,2.0,1),(2,'Steak','cookable',NULL,9.0,0),(NULL,'Water','ready_made',0.1,1.0,1),(1,'Tmp','ready_made',0.1,1.0,1);
             DELETE FROM items WHERE name = 'Tmp'; -- highest item id (4) used and deleted
             INSERT INTO waiters(full_name) VALUES ('Ann');
             INSERT INTO sales(waiter_id,total_amount,total_cost,created_at) VALUES (1,12,1,'2025-10-05 00:00:00');
             INSERT INTO sale_items(sale_id,item_id,item_name,item_type,quantity,unit_price,unit_cost,line_total,line_cost)
               VALUES (1,1,'Cola','ready_made',6,2.0,0.5,12.0,3.0);",
        )
        .unwrap();
        run_list(&conn, &MIGRATIONS[..=position("019_items_uuid")]).unwrap();
        conn
    }

    #[test]
    fn items_rows_become_uuids_and_keep_their_data() {
        let conn = items_migrated_with_data();
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM items"), 3);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM items WHERE length(id) = 36"), 3);
        assert_eq!(count(&conn, "SELECT COUNT(DISTINCT id) FROM items"), 3);
        let (legacy, active, cost): (i64, i64, Option<f64>) = conn
            .query_row("SELECT legacy_id, is_active, purchase_cost FROM items WHERE name='Steak'", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap();
        assert_eq!((legacy, active, cost), (2, 0, None));
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sqlite_master WHERE name = 'item_id_map'"), 0);
    }

    #[test]
    fn category_ids_are_remapped_to_uuids_and_foreign_keys_are_valid() {
        let conn = items_migrated_with_data();
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM pragma_foreign_key_check"), 0);
        let name: String = conn
            .query_row("SELECT c.name FROM items i JOIN categories c ON c.id = i.category_id WHERE i.name='Steak'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(name, "Grills");
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM items WHERE category_id IS NULL"), 1);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM items WHERE category_id IS NOT NULL AND length(category_id) = 36"), 2);
        // FK enforced against categories(id); ON DELETE SET NULL still applies
        assert!(conn.execute("INSERT INTO items(category_id,name,type,purchase_cost,selling_price) VALUES ('nope','X','ready_made',1,1)", []).is_err());
        conn.execute("DELETE FROM categories WHERE name = 'Drinks'", []).unwrap();
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM items WHERE name='Cola' AND category_id IS NULL"), 1);
    }

    #[test]
    fn sale_items_still_link_to_their_items() {
        let conn = items_migrated_with_data();
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sale_items"), 1);
        let name: String = conn
            .query_row("SELECT i.name FROM sale_items si JOIN items i ON i.legacy_id = si.item_id", [], |r| r.get(0))
            .unwrap();
        assert_eq!(name, "Cola");
        // sale_items FK is enforced against legacy_id, and RESTRICT still protects sold items
        assert!(conn.execute("INSERT INTO sale_items(sale_id,item_id,item_name,item_type,quantity,unit_price,line_total) VALUES (1,999,'X','cookable',1,1,1)", []).is_err());
        assert!(conn.execute("DELETE FROM items WHERE name = 'Cola'", []).is_err());
    }

    #[test]
    fn items_keep_checks_indexes_and_the_sale_items_schema_after_the_rebuild() {
        let conn = items_migrated_with_data();
        for name in ["idx_items_category", "idx_items_type", "idx_sale_items_sale", "idx_sale_items_item"] {
            assert_eq!(count(&conn, &format!("SELECT COUNT(*) FROM sqlite_master WHERE name = '{name}'")), 1, "{name} missing");
        }
        assert!(conn.execute("INSERT INTO items(name,type,purchase_cost,selling_price) VALUES ('Bad','ready_made',NULL,1)", []).is_err());
        assert!(conn.execute("INSERT INTO items(name,type,purchase_cost,selling_price) VALUES ('Bad2','cookable',1,1)", []).is_err());
        assert!(conn.execute("INSERT INTO items(name,type,purchase_cost,selling_price) VALUES ('Bad3','other',1,1)", []).is_err());
    }

    #[test]
    fn new_items_get_a_uuid_and_the_next_legacy_id_and_the_categories_trigger_is_gone() {
        let conn = items_migrated_with_data();
        conn.execute("INSERT INTO items(id,name,type,purchase_cost,selling_price) VALUES ('explicit-id','Tea','ready_made',1,1)", []).unwrap();
        conn.execute("INSERT INTO items(name,type,purchase_cost,selling_price) VALUES ('Juice','ready_made',1,1)", []).unwrap();
        assert_eq!(count(&conn, "SELECT legacy_id FROM items WHERE name='Tea'"), 4);
        assert_eq!(count(&conn, "SELECT legacy_id FROM items WHERE name='Juice'"), 5);
        assert_eq!(count(&conn, "SELECT length(id) FROM items WHERE name='Juice'"), 36);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sqlite_master WHERE name = 'trg_categories_legacy_id'"), 0);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sqlite_master WHERE name = 'trg_items_legacy_id'"), 1);
        conn.execute("INSERT INTO categories(name) VALUES ('Soups')", []).unwrap();
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM categories WHERE name='Soups' AND legacy_id IS NULL"), 1);
    }

    #[test]
    fn empty_items_table_migrates_and_full_list_is_idempotent() {
        let conn = fresh_before("019_items_uuid");
        run_list(&conn, &MIGRATIONS[..=position("019_items_uuid")]).unwrap();
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM items"), 0);
        crate::database::migrations::run(&conn).unwrap();
        crate::database::migrations::run(&conn).unwrap();
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM pragma_foreign_key_check"), 0);
    }

    // ---- 020 raw materials ----

    fn raw_materials_migrated_with_data() -> Connection {
        let conn = fresh_before("020_raw_materials_uuid");
        conn.execute_batch(
            "INSERT INTO raw_materials(name,unit,is_active) VALUES ('Meat','kg',1),('Oil','L',0),('Salt','kg',1);
             DELETE FROM raw_materials WHERE id = 2; -- gap in old ids
             INSERT INTO raw_materials(name,unit) VALUES ('Rice','kg');
             INSERT INTO raw_materials(name,unit) VALUES ('Tmp','kg');
             DELETE FROM raw_materials WHERE name = 'Tmp'; -- highest id (5) used and deleted
             INSERT INTO raw_material_purchases(raw_material_id,quantity,unit_cost,total_cost,purchase_date) VALUES
               (1,10,200,2000,'2026-10-05 00:00:00'),(4,5,40,200,'2026-10-06 00:00:00');
             INSERT INTO raw_material_month_closings(period_month) VALUES ('2026-10-01');
             INSERT INTO raw_material_month_closing_lines(closing_id,raw_material_id,purchased_quantity,purchased_value,remaining_quantity,closing_value)
               VALUES (1,1,10,2000,4,800);",
        )
        .unwrap();
        run_list(&conn, &MIGRATIONS[..=position("020_raw_materials_uuid")]).unwrap();
        conn
    }

    #[test]
    fn raw_materials_become_uuids_and_keep_their_data() {
        let conn = raw_materials_migrated_with_data();
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM raw_materials"), 3);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM raw_materials WHERE length(id) = 36"), 3);
        assert_eq!(count(&conn, "SELECT COUNT(DISTINCT id) FROM raw_materials"), 3);
        let (legacy, unit): (i64, String) = conn
            .query_row("SELECT legacy_id, unit FROM raw_materials WHERE name='Rice'", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        assert_eq!((legacy, unit.as_str()), (4, "kg"));
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sqlite_master WHERE name = 'raw_material_id_map'"), 0);
    }

    #[test]
    fn purchases_and_closing_lines_still_link_and_foreign_keys_are_valid() {
        let conn = raw_materials_migrated_with_data();
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM pragma_foreign_key_check"), 0);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM raw_material_purchases"), 2);
        let name: String = conn
            .query_row("SELECT m.name FROM raw_material_purchases p JOIN raw_materials m ON m.legacy_id = p.raw_material_id WHERE p.total_cost = 200", [], |r| r.get(0))
            .unwrap();
        assert_eq!(name, "Rice");
        let line: String = conn
            .query_row("SELECT m.name FROM raw_material_month_closing_lines l JOIN raw_materials m ON m.legacy_id = l.raw_material_id", [], |r| r.get(0))
            .unwrap();
        assert_eq!(line, "Meat");
        // FKs are enforced against legacy_id; RESTRICT still protects materials in use
        assert!(conn.execute("INSERT INTO raw_material_purchases(raw_material_id,quantity,unit_cost,total_cost) VALUES (999,1,1,1)", []).is_err());
        assert!(conn.execute("DELETE FROM raw_materials WHERE name = 'Meat'", []).is_err());
    }

    #[test]
    fn guard_triggers_and_indexes_survive_on_both_child_tables() {
        let conn = raw_materials_migrated_with_data();
        for name in ["idx_rm_purchases_material", "idx_rm_purchases_date", "idx_rm_closing_lines_material", "trg_raw_materials_updated_at", "trg_rm_purchases_updated_at"] {
            assert_eq!(count(&conn, &format!("SELECT COUNT(*) FROM sqlite_master WHERE name = '{name}'")), 1, "{name} missing");
        }
        // closed-month guard from 012/013 still fires
        conn.execute("UPDATE raw_material_month_closings SET status='closed', closed_at=datetime('now') WHERE id=1", []).unwrap();
        assert!(conn.execute("INSERT INTO raw_material_purchases(raw_material_id,quantity,unit_cost,total_cost,purchase_date) VALUES (1,1,100,100,'2026-10-07 12:00:00')", []).is_err());
        assert!(conn.execute("DELETE FROM raw_material_purchases WHERE total_cost = 2000", []).is_err());
        // closing-line CHECKs survive
        assert!(conn.execute("INSERT INTO raw_material_month_closing_lines(closing_id,raw_material_id,remaining_quantity,closing_value) VALUES (1,4,999,1)", []).is_err());
    }

    #[test]
    fn material_names_are_unique_among_live_rows_only_and_updated_at_trigger_works() {
        let conn = raw_materials_migrated_with_data();
        assert!(conn.execute("INSERT INTO raw_materials(name,unit) VALUES ('Meat','kg')", []).is_err());
        conn.execute("UPDATE raw_materials SET deleted_at = datetime('now') WHERE name = 'Salt'", []).unwrap();
        conn.execute("INSERT INTO raw_materials(name,unit) VALUES ('Salt','kg')", []).unwrap();
        conn.execute("UPDATE raw_materials SET updated_at = '2000-01-01 00:00:00' WHERE name = 'Meat'", []).unwrap();
        assert_ne!(
            conn.query_row::<String, _, _>("SELECT updated_at FROM raw_materials WHERE name='Meat'", [], |r| r.get(0)).unwrap(),
            "2000-01-01 00:00:00"
        );
    }

    #[test]
    fn new_materials_get_a_uuid_and_the_next_legacy_id() {
        let conn = raw_materials_migrated_with_data();
        conn.execute("INSERT INTO raw_materials(id,name,unit) VALUES ('explicit-id','Sugar','kg')", []).unwrap();
        conn.execute("INSERT INTO raw_materials(name,unit) VALUES ('Flour','kg')", []).unwrap();
        assert_eq!(count(&conn, "SELECT legacy_id FROM raw_materials WHERE name='Sugar'"), 5);
        assert_eq!(count(&conn, "SELECT legacy_id FROM raw_materials WHERE name='Flour'"), 6);
        assert_eq!(count(&conn, "SELECT length(id) FROM raw_materials WHERE name='Flour'"), 36);
        conn.execute("INSERT INTO raw_material_purchases(raw_material_id,quantity,unit_cost,total_cost) VALUES (5,1,1,1)", []).unwrap();
    }

    #[test]
    fn empty_raw_materials_table_migrates_and_full_list_is_idempotent() {
        let conn = fresh_before("020_raw_materials_uuid");
        run_list(&conn, &MIGRATIONS[..=position("020_raw_materials_uuid")]).unwrap();
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM raw_materials"), 0);
        crate::database::migrations::run(&conn).unwrap();
        crate::database::migrations::run(&conn).unwrap();
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM pragma_foreign_key_check"), 0);
    }

    // ---- 021 raw material purchases ----

    fn purchases_migrated_with_data() -> Connection {
        let conn = fresh_before("021_raw_material_purchases_uuid");
        seed_purchases(&conn);
        run_list(&conn, &MIGRATIONS[..=position("021_raw_material_purchases_uuid")]).unwrap();
        conn
    }

    /// Old-schema data (integer ids) for the 021 tests: old purchase ids 1 and 3
    /// survive, id 2 was deleted (gap), and October 2026 has a draft closing.
    fn seed_purchases(conn: &Connection) {
        conn.execute_batch(
            "INSERT INTO raw_materials(name,unit) VALUES ('Meat','kg'),('Rice','kg');
             INSERT INTO raw_material_purchases(raw_material_id,quantity,unit_cost,total_cost,purchase_date) VALUES
               (1,10,200,2000,'2026-10-05 00:00:00'),(2,5,40,200,'2026-10-06 00:00:00');
             INSERT INTO raw_material_purchases(raw_material_id,quantity,unit_cost,total_cost,supplier,note,purchase_date,created_at)
               VALUES (2,3,50,150,'Abe','sack','2026-09-20 08:00:00','2026-09-20 08:01:00');
             DELETE FROM raw_material_purchases WHERE id = 2;
             INSERT INTO raw_material_month_closings(period_month) VALUES ('2026-10-01');
             INSERT INTO raw_material_month_closing_lines(closing_id,raw_material_id,purchased_quantity,purchased_value,remaining_quantity,closing_value)
               VALUES (1,1,10,2000,4,800);",
        )
        .unwrap();
    }

    fn material_uuid(conn: &Connection, name: &str) -> String {
        conn.query_row("SELECT id FROM raw_materials WHERE name = ?1", [name], |r| r.get(0)).unwrap()
    }

    #[test]
    fn purchases_become_uuids_and_keep_their_data() {
        let conn = purchases_migrated_with_data();
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM raw_material_purchases"), 2);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM raw_material_purchases WHERE length(id) = 36"), 2);
        assert_eq!(count(&conn, "SELECT COUNT(DISTINCT id) FROM raw_material_purchases"), 2);
        let ty: String = conn.query_row("SELECT type FROM pragma_table_info('raw_material_purchases') WHERE name='id'", [], |r| r.get(0)).unwrap();
        assert_eq!(ty, "TEXT");
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sqlite_master WHERE name = 'purchase_id_map'"), 0);
        // money and text columns are untouched
        assert_eq!(count(&conn, "SELECT CAST(SUM(total_cost) AS INTEGER) FROM raw_material_purchases"), 2150);
        let (qty, supplier, note, date, created): (f64, Option<String>, Option<String>, String, String) = conn
            .query_row(
                "SELECT quantity, supplier, note, purchase_date, created_at FROM raw_material_purchases WHERE total_cost = 150",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .unwrap();
        assert_eq!((qty, supplier.as_deref(), note.as_deref()), (3.0, Some("Abe"), Some("sack")));
        assert_eq!((date.as_str(), created.as_str()), ("2026-09-20 08:00:00", "2026-09-20 08:01:00"));
        // the sync columns exist and start empty
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM raw_material_purchases WHERE restaurant_id IS NULL AND device_id IS NULL AND deleted_at IS NULL"), 2);
    }

    #[test]
    fn purchase_material_ids_are_remapped_to_uuids_and_foreign_keys_are_valid() {
        let conn = purchases_migrated_with_data();
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM pragma_foreign_key_check"), 0);
        let ty: String = conn.query_row("SELECT type FROM pragma_table_info('raw_material_purchases') WHERE name='raw_material_id'", [], |r| r.get(0)).unwrap();
        assert_eq!(ty, "TEXT");
        let name: String = conn
            .query_row("SELECT m.name FROM raw_material_purchases p JOIN raw_materials m ON m.id = p.raw_material_id WHERE p.total_cost = 2000", [], |r| r.get(0))
            .unwrap();
        assert_eq!(name, "Meat");
        let name: String = conn
            .query_row("SELECT m.name FROM raw_material_purchases p JOIN raw_materials m ON m.id = p.raw_material_id WHERE p.total_cost = 150", [], |r| r.get(0))
            .unwrap();
        assert_eq!(name, "Rice");
        // the month-closing lines are still on the old integer bridge
        let name: String = conn
            .query_row("SELECT m.name FROM raw_material_month_closing_lines l JOIN raw_materials m ON m.legacy_id = l.raw_material_id", [], |r| r.get(0))
            .unwrap();
        assert_eq!(name, "Meat");
        // FK enforced on the UUID; RESTRICT on a material that has purchases
        assert!(conn.execute("INSERT INTO raw_material_purchases(raw_material_id,quantity,unit_cost,total_cost) VALUES ('999',1,1,1)", []).is_err());
        assert!(conn.execute("DELETE FROM raw_materials WHERE name = 'Meat'", []).is_err());
    }

    #[test]
    fn purchase_checks_indexes_and_updated_at_trigger_survive() {
        let conn = purchases_migrated_with_data();
        for name in [
            "idx_rm_purchases_material",
            "idx_rm_purchases_date",
            "trg_rm_purchases_updated_at",
            "trg_rm_closed_purchase_insert",
            "trg_rm_closed_purchase_update",
            "trg_rm_closed_purchase_delete",
        ] {
            assert_eq!(count(&conn, &format!("SELECT COUNT(*) FROM sqlite_master WHERE name = '{name}'")), 1, "{name} missing");
        }
        let meat = material_uuid(&conn, "Meat");
        assert!(conn.execute("INSERT INTO raw_material_purchases(raw_material_id,quantity,unit_cost,total_cost) VALUES (?1,0,1,0)", [&meat]).is_err());
        assert!(conn.execute("INSERT INTO raw_material_purchases(raw_material_id,quantity,unit_cost,total_cost) VALUES (?1,1,-1,-1)", [&meat]).is_err());
        conn.execute("UPDATE raw_material_purchases SET updated_at = '2000-01-01 00:00:00' WHERE total_cost = 150", []).unwrap();
        assert_ne!(
            conn.query_row::<String, _, _>("SELECT updated_at FROM raw_material_purchases WHERE total_cost = 150", [], |r| r.get(0)).unwrap(),
            "2000-01-01 00:00:00"
        );
    }

    #[test]
    fn closed_month_guard_still_rejects_purchase_changes_after_the_rebuild() {
        let conn = purchases_migrated_with_data();
        let meat = material_uuid(&conn, "Meat");
        let october: String = conn.query_row("SELECT id FROM raw_material_purchases WHERE total_cost = 2000", [], |r| r.get(0)).unwrap();
        let september: String = conn.query_row("SELECT id FROM raw_material_purchases WHERE total_cost = 150", [], |r| r.get(0)).unwrap();
        conn.execute("UPDATE raw_material_month_closings SET status='closed', closed_at=datetime('now') WHERE id=1", []).unwrap();
        // insert, update and delete inside the closed month are all rejected
        assert!(conn.execute("INSERT INTO raw_material_purchases(raw_material_id,quantity,unit_cost,total_cost,purchase_date) VALUES (?1,1,100,100,'2026-10-07 12:00:00')", [&meat]).is_err());
        assert!(conn.execute("UPDATE raw_material_purchases SET total_cost = 2001 WHERE id = ?1", [&october]).is_err());
        assert!(conn.execute("DELETE FROM raw_material_purchases WHERE id = ?1", [&october]).is_err());
        // moving a purchase INTO the closed month is rejected too
        assert!(conn.execute("UPDATE raw_material_purchases SET purchase_date = '2026-10-08 00:00:00' WHERE id = ?1", [&september]).is_err());
        // other months are still editable
        conn.execute("UPDATE raw_material_purchases SET total_cost = 151 WHERE id = ?1", [&september]).unwrap();
        conn.execute("INSERT INTO raw_material_purchases(raw_material_id,quantity,unit_cost,total_cost,purchase_date) VALUES (?1,1,100,100,'2026-11-02 12:00:00')", [&meat]).unwrap();
    }

    #[test]
    fn new_purchases_get_a_default_uuid_and_can_carry_sync_columns() {
        let conn = purchases_migrated_with_data();
        let rice = material_uuid(&conn, "Rice");
        conn.execute("INSERT INTO raw_material_purchases(raw_material_id,quantity,unit_cost,total_cost) VALUES (?1,1,1,1)", [&rice]).unwrap(); // raw insert: default id
        conn.execute(
            "INSERT INTO raw_material_purchases(id,raw_material_id,quantity,unit_cost,total_cost,restaurant_id,device_id) VALUES ('explicit-id',?1,2,2,4,'r1','d1')",
            [&rice],
        )
        .unwrap();
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM raw_material_purchases WHERE length(id) = 36"), 3);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM raw_material_purchases WHERE id = 'explicit-id' AND restaurant_id = 'r1' AND device_id = 'd1'"), 1);
    }

    #[test]
    fn a_purchase_with_a_missing_material_rolls_the_whole_migration_back() {
        let conn = fresh_before("021_raw_material_purchases_uuid");
        seed_purchases(&conn);
        run_list(&conn, &MIGRATIONS[..position("021_raw_material_purchases_uuid")]).unwrap();
        // simulate corrupt data: a purchase whose material is gone (FKs off)
        conn.execute_batch("PRAGMA foreign_keys = OFF; DELETE FROM raw_materials WHERE name = 'Meat';").unwrap();
        assert!(run_list(&conn, &MIGRATIONS[..=position("021_raw_material_purchases_uuid")]).is_err());
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM schema_migrations WHERE filename = '021_raw_material_purchases_uuid'"), 0);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM raw_material_purchases"), 2);
        let ty: String = conn.query_row("SELECT type FROM pragma_table_info('raw_material_purchases') WHERE name='id'", [], |r| r.get(0)).unwrap();
        assert_eq!(ty, "INTEGER", "the old table must be untouched");
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sqlite_master WHERE name IN ('purchase_id_map', 'raw_material_purchases_rebuild_new')"), 0);
    }

    #[test]
    fn empty_purchases_table_migrates_and_full_list_is_idempotent() {
        let conn = fresh_before("021_raw_material_purchases_uuid");
        run_list(&conn, &MIGRATIONS[..=position("021_raw_material_purchases_uuid")]).unwrap();
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM raw_material_purchases"), 0);
        crate::database::migrations::run(&conn).unwrap();
        crate::database::migrations::run(&conn).unwrap();
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM pragma_foreign_key_check"), 0);
        assert!(MIGRATIONS.iter().any(|m| m.name == "021_raw_material_purchases_uuid"));
    }

    // ---- 022 month closings ----

    const CLOSINGS: &str = "022_month_closings_uuid";

    /// Old-schema data (integer ids): September is closed (Rice line + two audit
    /// rows), October is a draft with a Meat line (from `seed_purchases`).
    fn seed_closings(conn: &Connection) {
        seed_purchases(conn);
        conn.execute_batch(
            "INSERT INTO raw_material_month_closings(period_month,status,closed_at) VALUES ('2026-09-01','closed','2026-10-01 05:00:00');
             INSERT INTO raw_material_month_closing_lines(closing_id,raw_material_id,opening_quantity,opening_value,purchased_quantity,purchased_value,remaining_quantity,closing_value)
               VALUES (2,2,1,20,3,150,2,90);
             INSERT INTO raw_material_closing_audit(closing_id,action,reason,recorded_at) VALUES
               (2,'reopen','miscounted rice','2026-10-02 08:00:00'),(2,'reopen','recount done','2026-10-03 08:00:00');",
        )
        .unwrap();
    }

    fn closings_migrated_with_data() -> Connection {
        let conn = fresh_before("021_raw_material_purchases_uuid");
        seed_closings(&conn);
        run_list(&conn, &MIGRATIONS[..=position(CLOSINGS)]).unwrap();
        conn
    }

    #[test]
    fn closing_rows_become_uuids_and_keep_their_data() {
        let conn = closings_migrated_with_data();
        for table in ["raw_material_month_closings", "raw_material_month_closing_lines", "raw_material_closing_audit"] {
            let ty: String = conn.query_row(&format!("SELECT type FROM pragma_table_info('{table}') WHERE name='id'"), [], |r| r.get(0)).unwrap();
            assert_eq!(ty, "TEXT", "{table}");
            assert_eq!(count(&conn, &format!("SELECT COUNT(*) FROM {table} WHERE length(id) = 36")), count(&conn, &format!("SELECT COUNT(*) FROM {table}")), "{table}");
            assert_eq!(count(&conn, &format!("SELECT COUNT(*) FROM {table} WHERE restaurant_id IS NULL AND device_id IS NULL AND deleted_at IS NULL")), count(&conn, &format!("SELECT COUNT(*) FROM {table}")), "{table}");
        }
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM raw_material_month_closings"), 2);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM raw_material_month_closing_lines"), 2);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM raw_material_closing_audit"), 2);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sqlite_master WHERE name IN ('closing_id_map','closing_line_id_map','closing_audit_id_map')"), 0);
        let (status, closed_at): (String, Option<String>) = conn
            .query_row("SELECT status, closed_at FROM raw_material_month_closings WHERE period_month='2026-09-01'", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        assert_eq!((status.as_str(), closed_at.as_deref()), ("closed", Some("2026-10-01 05:00:00")));
        let (open_q, open_v, bought_q, bought_v, rem, closing): (f64, f64, f64, f64, f64, f64) = conn
            .query_row(
                "SELECT opening_quantity,opening_value,purchased_quantity,purchased_value,remaining_quantity,closing_value FROM raw_material_month_closing_lines l
                 JOIN raw_materials m ON m.id = l.raw_material_id WHERE m.name='Rice'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
            )
            .unwrap();
        assert_eq!((open_q, open_v, bought_q, bought_v, rem, closing), (1.0, 20.0, 3.0, 150.0, 2.0, 90.0));
    }

    #[test]
    fn lines_and_audit_follow_their_closing_and_materials_are_remapped_to_uuids() {
        let conn = closings_migrated_with_data();
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM pragma_foreign_key_check"), 0);
        let ty: String = conn.query_row("SELECT type FROM pragma_table_info('raw_material_month_closing_lines') WHERE name='raw_material_id'", [], |r| r.get(0)).unwrap();
        assert_eq!(ty, "TEXT");
        let meat_month: String = conn
            .query_row(
                "SELECT c.period_month FROM raw_material_month_closing_lines l
                 JOIN raw_material_month_closings c ON c.id = l.closing_id
                 JOIN raw_materials m ON m.id = l.raw_material_id WHERE m.name='Meat'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(meat_month, "2026-10-01");
        let rice_month: String = conn
            .query_row(
                "SELECT c.period_month FROM raw_material_month_closing_lines l
                 JOIN raw_material_month_closings c ON c.id = l.closing_id
                 JOIN raw_materials m ON m.id = l.raw_material_id WHERE m.name='Rice'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(rice_month, "2026-09-01");
        assert_eq!(
            count(&conn, "SELECT COUNT(*) FROM raw_material_closing_audit a JOIN raw_material_month_closings c ON c.id = a.closing_id WHERE c.period_month='2026-09-01'"),
            2
        );
        // FKs are enforced on the UUIDs: unknown ids are rejected, RESTRICT/CASCADE behave as before
        assert!(conn.execute("INSERT INTO raw_material_month_closing_lines(closing_id,raw_material_id) VALUES ('nope','nope')", []).is_err());
        assert!(conn.execute("DELETE FROM raw_materials WHERE name = 'Meat'", []).is_err());
        let sept: String = conn.query_row("SELECT id FROM raw_material_month_closings WHERE period_month='2026-09-01'", [], |r| r.get(0)).unwrap();
        assert!(conn.execute("DELETE FROM raw_material_month_closings WHERE id = ?1", [&sept]).is_err(), "audit rows RESTRICT deleting a closing");
        let oct: String = conn.query_row("SELECT id FROM raw_material_month_closings WHERE period_month='2026-10-01'", [], |r| r.get(0)).unwrap();
        conn.execute("DELETE FROM raw_material_month_closings WHERE id = ?1", [&oct]).unwrap();
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM raw_material_month_closing_lines"), 1, "lines CASCADE with their closing");
    }

    #[test]
    fn closing_checks_indexes_and_guard_triggers_survive() {
        let conn = closings_migrated_with_data();
        for name in [
            "idx_rm_closings_status_month",
            "idx_rm_closing_lines_material",
            "idx_rm_closing_audit_closing",
            "trg_rm_closed_purchase_insert",
            "trg_rm_closed_purchase_update",
            "trg_rm_closed_purchase_delete",
            "trg_closed_month_sale_insert",
            "trg_closed_month_expense_insert",
        ] {
            assert_eq!(count(&conn, &format!("SELECT COUNT(*) FROM sqlite_master WHERE name = '{name}'")), 1, "{name} missing");
        }
        // CHECKs and UNIQUEs survive
        assert!(conn.execute("INSERT INTO raw_material_month_closings(period_month) VALUES ('2026-09-01')", []).is_err());
        assert!(conn.execute("INSERT INTO raw_material_month_closings(period_month) VALUES ('2026-09-15')", []).is_err());
        assert!(conn.execute("INSERT INTO raw_material_month_closings(period_month,status) VALUES ('2026-12-01','closed')", []).is_err());
        let rice = material_uuid(&conn, "Rice");
        let sept: String = conn.query_row("SELECT id FROM raw_material_month_closings WHERE period_month='2026-09-01'", [], |r| r.get(0)).unwrap();
        assert!(conn.execute("INSERT INTO raw_material_month_closing_lines(closing_id,raw_material_id) VALUES (?1,?2)", [&sept, &rice]).is_err(), "one line per material");
        assert!(conn.execute("UPDATE raw_material_month_closing_lines SET remaining_quantity = 99 WHERE closing_id = ?1", [&sept]).is_err());
        assert!(conn.execute("INSERT INTO raw_material_closing_audit(closing_id,action,reason) VALUES (?1,'reopen','abc')", [&sept]).is_err());
        // the closed-month purchase guard still reads the rebuilt closings table
        let meat = material_uuid(&conn, "Meat");
        assert!(conn.execute("INSERT INTO raw_material_purchases(raw_material_id,quantity,unit_cost,total_cost,purchase_date) VALUES (?1,1,100,100,'2026-09-07 12:00:00')", [&meat]).is_err());
        conn.execute("UPDATE raw_material_month_closings SET status='draft', closed_at=NULL WHERE id=?1", [&sept]).unwrap();
        conn.execute("INSERT INTO raw_material_purchases(raw_material_id,quantity,unit_cost,total_cost,purchase_date) VALUES (?1,1,100,100,'2026-09-07 12:00:00')", [&meat]).unwrap();
    }

    #[test]
    fn the_raw_materials_bridge_ends_with_022() {
        let conn = closings_migrated_with_data();
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sqlite_master WHERE name = 'trg_raw_materials_legacy_id'"), 0);
        // the legacy_id column stays as a record of the old integer id
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM raw_materials WHERE name = 'Meat' AND legacy_id = 1"), 1);
        conn.execute("INSERT INTO raw_materials(name,unit) VALUES ('Salt','kg')", []).unwrap();
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM raw_materials WHERE name = 'Salt' AND legacy_id IS NULL"), 1);
    }

    #[test]
    fn new_closing_rows_get_a_default_uuid_and_can_carry_sync_columns() {
        let conn = closings_migrated_with_data();
        conn.execute("INSERT INTO raw_material_month_closings(period_month) VALUES ('2026-11-01')", []).unwrap();
        conn.execute("INSERT INTO raw_material_month_closings(id,period_month,restaurant_id,device_id) VALUES ('explicit-id','2026-12-01','r1','d1')", []).unwrap();
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM raw_material_month_closings WHERE period_month='2026-11-01' AND length(id) = 36"), 1);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM raw_material_month_closings WHERE id='explicit-id' AND restaurant_id='r1' AND device_id='d1'"), 1);
        conn.execute("INSERT INTO raw_material_closing_audit(closing_id,action,reason) VALUES ('explicit-id','reopen','needs a fix')", []).unwrap();
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM raw_material_closing_audit WHERE length(id) = 36"), 3);
    }

    #[test]
    fn a_line_with_a_missing_material_rolls_the_whole_migration_back() {
        let conn = fresh_before("021_raw_material_purchases_uuid");
        seed_closings(&conn);
        run_list(&conn, &MIGRATIONS[..position(CLOSINGS)]).unwrap();
        // simulate corrupt data: a closing line whose material is gone (FKs off)
        conn.execute_batch("PRAGMA foreign_keys = OFF; DROP TRIGGER trg_rm_closed_purchase_delete; DELETE FROM raw_material_purchases; DELETE FROM raw_materials WHERE name = 'Rice';").unwrap();
        assert!(run_list(&conn, &MIGRATIONS[..=position(CLOSINGS)]).is_err());
        assert_eq!(count(&conn, &format!("SELECT COUNT(*) FROM schema_migrations WHERE filename = '{CLOSINGS}'")), 0);
        for table in ["raw_material_month_closings", "raw_material_month_closing_lines", "raw_material_closing_audit"] {
            let ty: String = conn.query_row(&format!("SELECT type FROM pragma_table_info('{table}') WHERE name='id'"), [], |r| r.get(0)).unwrap();
            assert_eq!(ty, "INTEGER", "{table} must be untouched");
        }
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM raw_material_month_closing_lines"), 2);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sqlite_master WHERE name LIKE '%_id_map' OR name LIKE '%_rebuild_new'"), 0);
    }

    #[test]
    fn empty_closing_tables_migrate_and_full_list_is_idempotent() {
        let conn = fresh_before(CLOSINGS);
        run_list(&conn, &MIGRATIONS[..=position(CLOSINGS)]).unwrap();
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM raw_material_month_closings"), 0);
        crate::database::migrations::run(&conn).unwrap();
        crate::database::migrations::run(&conn).unwrap();
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM pragma_foreign_key_check"), 0);
        assert!(MIGRATIONS.iter().any(|m| m.name == CLOSINGS));
    }

    // ---- 023 expenses ----

    const EXPENSES: &str = "023_expenses_uuid";

    fn expenses_migrated_with_data() -> Connection {
        let conn = fresh_before(EXPENSES);
        conn.execute_batch(
            "INSERT INTO expenses(category,description,amount,expense_date,note,created_at) VALUES
               ('Rent','October',500,'2026-10-01 06:00:00','paid cash','2026-10-01 06:01:00'),
               ('Utilities',NULL,45.5,'2026-10-09 06:00:00',NULL,'2026-10-09 06:01:00'),
               ('Other','tmp',1,'2026-10-10 06:00:00',NULL,'2026-10-10 06:01:00');
             DELETE FROM expenses WHERE category = 'Other'; -- gap in old ids",
        )
        .unwrap();
        run_list(&conn, &MIGRATIONS[..=position(EXPENSES)]).unwrap();
        conn
    }

    #[test]
    fn expenses_become_uuids_and_keep_their_data() {
        let conn = expenses_migrated_with_data();
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM expenses"), 2);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM expenses WHERE length(id) = 36"), 2);
        assert_eq!(count(&conn, "SELECT COUNT(DISTINCT id) FROM expenses"), 2);
        let ty: String = conn.query_row("SELECT type FROM pragma_table_info('expenses') WHERE name='id'", [], |r| r.get(0)).unwrap();
        assert_eq!(ty, "TEXT");
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sqlite_master WHERE name = 'expense_id_map'"), 0);
        let (desc, amount, date, note, created): (Option<String>, f64, String, Option<String>, String) = conn
            .query_row(
                "SELECT description, amount, expense_date, note, created_at FROM expenses WHERE category = 'Rent'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .unwrap();
        assert_eq!((desc.as_deref(), amount, date.as_str(), note.as_deref()), (Some("October"), 500.0, "2026-10-01 06:00:00", Some("paid cash")));
        assert_eq!(created, "2026-10-01 06:01:00");
        assert_eq!(count(&conn, "SELECT CAST(SUM(amount) * 10 AS INTEGER) FROM expenses"), 5455);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM expenses WHERE restaurant_id IS NULL AND device_id IS NULL AND deleted_at IS NULL"), 2);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM pragma_foreign_key_check"), 0);
    }

    #[test]
    fn expense_checks_indexes_and_triggers_survive() {
        let conn = expenses_migrated_with_data();
        for name in [
            "idx_expenses_date",
            "idx_expenses_category",
            "trg_expenses_updated_at",
            "trg_closed_month_expense_insert",
            "trg_closed_month_expense_update",
            "trg_closed_month_expense_delete",
        ] {
            assert_eq!(count(&conn, &format!("SELECT COUNT(*) FROM sqlite_master WHERE name = '{name}'")), 1, "{name} missing");
        }
        assert!(conn.execute("INSERT INTO expenses(category,amount) VALUES ('Rent',0)", []).is_err());
        conn.execute("UPDATE expenses SET updated_at = '2000-01-01 00:00:00' WHERE category = 'Utilities'", []).unwrap();
        assert_ne!(
            conn.query_row::<String, _, _>("SELECT updated_at FROM expenses WHERE category = 'Utilities'", [], |r| r.get(0)).unwrap(),
            "2000-01-01 00:00:00"
        );
        // closed-month guard still fires on the rebuilt table
        conn.execute("INSERT INTO raw_material_month_closings(period_month,status,closed_at) VALUES ('2026-10-01','closed',datetime('now'))", []).unwrap();
        assert!(conn.execute("INSERT INTO expenses(category,amount,expense_date) VALUES ('Rent',5,'2026-10-06 00:00:00')", []).is_err());
        assert!(conn.execute("UPDATE expenses SET amount = 501 WHERE category = 'Rent'", []).is_err());
        assert!(conn.execute("DELETE FROM expenses WHERE category = 'Rent'", []).is_err());
        conn.execute("INSERT INTO expenses(category,amount,expense_date) VALUES ('Rent',5,'2026-11-06 00:00:00')", []).unwrap();
    }

    #[test]
    fn new_expenses_get_a_default_uuid_and_can_carry_sync_columns() {
        let conn = expenses_migrated_with_data();
        conn.execute("INSERT INTO expenses(category,amount) VALUES ('Fuel',3)", []).unwrap();
        conn.execute("INSERT INTO expenses(id,category,amount,restaurant_id,device_id) VALUES ('explicit-id','Fuel',4,'r1','d1')", []).unwrap();
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM expenses WHERE length(id) = 36"), 3);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM expenses WHERE id = 'explicit-id' AND restaurant_id = 'r1' AND device_id = 'd1'"), 1);
    }

    #[test]
    fn empty_expenses_table_migrates_and_full_list_is_idempotent() {
        let conn = fresh_before(EXPENSES);
        run_list(&conn, &MIGRATIONS[..=position(EXPENSES)]).unwrap();
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM expenses"), 0);
        crate::database::migrations::run(&conn).unwrap();
        crate::database::migrations::run(&conn).unwrap();
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM pragma_foreign_key_check"), 0);
        assert!(MIGRATIONS.iter().any(|m| m.name == EXPENSES));
    }

    // ---- 024 sales ----

    const SALES: &str = "024_sales_uuid";

    fn sales_migrated_with_data() -> Connection {
        let conn = fresh_before(SALES);
        conn.execute_batch(
            "INSERT INTO users(username,password_hash,full_name) VALUES ('admin','x','Admin');
             INSERT INTO waiters(full_name) VALUES ('Ann'),('Bob');
             INSERT INTO items(name,type,purchase_cost,selling_price) VALUES ('Cola','ready_made',0.5,2.0);
             INSERT INTO sales(waiter_id,user_id,total_quantity,total_amount,total_cost,total_profit,payment_method,is_settled,settled_at,note,created_at,updated_at)
               VALUES ((SELECT legacy_id FROM waiters WHERE full_name='Ann'),1,3,60,15,45,'card',1,'2025-10-06 08:00:00','first','2025-10-05 08:00:00','2025-10-06 08:00:00'),
                      ((SELECT legacy_id FROM waiters WHERE full_name='Bob'),NULL,1,20,5,15,'cash',0,NULL,NULL,'2025-10-06 09:00:00','2025-10-06 09:00:00'),
                      ((SELECT legacy_id FROM waiters WHERE full_name='Ann'),1,9,9,9,0,'other',0,NULL,'tmp','2025-10-07 09:00:00','2025-10-07 09:00:00');
             UPDATE sales SET is_reversed = 1, reversed_at = '2025-10-06 10:00:00' WHERE total_amount = 20;
             DELETE FROM sales WHERE note = 'tmp'; -- highest old id (3) used and deleted
             INSERT INTO sale_items(sale_id,item_id,item_name,item_type,quantity,unit_price,unit_cost,line_total,line_cost)
               VALUES (1,1,'Cola','ready_made',3,20,5,60,15);",
        )
        .unwrap();
        run_list(&conn, &MIGRATIONS[..=position(SALES)]).unwrap();
        conn
    }

    #[test]
    fn sales_become_uuids_and_keep_their_data_and_totals() {
        let conn = sales_migrated_with_data();
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sales"), 2);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sales WHERE length(id) = 36"), 2);
        assert_eq!(count(&conn, "SELECT COUNT(DISTINCT id) FROM sales"), 2);
        let ty: String = conn.query_row("SELECT type FROM pragma_table_info('sales') WHERE name='id'", [], |r| r.get(0)).unwrap();
        assert_eq!(ty, "TEXT");
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sqlite_master WHERE name = 'sale_id_map'"), 0);
        let (legacy, qty, method, settled, settled_at, note, created): (i64, i64, String, i64, Option<String>, Option<String>, String) = conn
            .query_row(
                "SELECT legacy_id,total_quantity,payment_method,is_settled,settled_at,note,created_at FROM sales WHERE total_amount = 60",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)),
            )
            .unwrap();
        assert_eq!((legacy, qty, method.as_str(), settled), (1, 3, "card", 1));
        assert_eq!((settled_at.as_deref(), note.as_deref(), created.as_str()), (Some("2025-10-06 08:00:00"), Some("first"), "2025-10-05 08:00:00"));
        // fingerprint totals unchanged
        assert_eq!(count(&conn, "SELECT CAST(SUM(total_amount) AS INTEGER) FROM sales"), 80);
        assert_eq!(count(&conn, "SELECT CAST(SUM(total_cost) AS INTEGER) FROM sales"), 20);
        assert_eq!(count(&conn, "SELECT CAST(SUM(total_profit) AS INTEGER) FROM sales"), 60);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sales WHERE restaurant_id IS NULL AND device_id IS NULL AND deleted_at IS NULL"), 2);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM pragma_foreign_key_check"), 0);
    }

    #[test]
    fn reversal_columns_and_user_ids_are_kept() {
        let conn = sales_migrated_with_data();
        let (rev, rev_at): (i64, Option<String>) = conn
            .query_row("SELECT is_reversed, reversed_at FROM sales WHERE total_amount = 20", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        assert_eq!((rev, rev_at.as_deref()), (1, Some("2025-10-06 10:00:00")));
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sales WHERE is_reversed = 0"), 1);
        // user_id stays the old integer until users are converted (P1-48)
        assert_eq!(count(&conn, "SELECT user_id FROM sales WHERE total_amount = 60"), 1);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sales WHERE user_id IS NULL"), 1);
        let ty: String = conn.query_row("SELECT type FROM pragma_table_info('sales') WHERE name='user_id'", [], |r| r.get(0)).unwrap();
        assert_eq!(ty, "INTEGER");
    }

    #[test]
    fn waiter_ids_are_remapped_to_uuids_and_foreign_keys_are_enforced() {
        let conn = sales_migrated_with_data();
        let name: String = conn
            .query_row("SELECT w.full_name FROM sales s JOIN waiters w ON w.id = s.waiter_id WHERE s.total_amount = 20", [], |r| r.get(0))
            .unwrap();
        assert_eq!(name, "Bob");
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sales WHERE length(waiter_id) = 36"), 2);
        assert!(conn.execute("INSERT INTO sales(waiter_id,total_amount) VALUES ('no-such-waiter',1)", []).is_err());
        // RESTRICT: a waiter with sales cannot be deleted; user is SET NULL
        assert!(conn.execute("DELETE FROM waiters WHERE full_name='Ann'", []).is_err());
        conn.execute("DELETE FROM users WHERE username='admin'", []).unwrap();
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sales WHERE user_id IS NULL"), 2);
    }

    #[test]
    fn sale_items_still_link_to_their_sales_through_the_legacy_bridge() {
        let conn = sales_migrated_with_data();
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sale_items"), 1);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sale_items si JOIN sales s ON s.legacy_id = si.sale_id WHERE s.total_amount = 60"), 1);
        let sql: String = conn.query_row("SELECT sql FROM sqlite_master WHERE name = 'sale_items'", [], |r| r.get(0)).unwrap();
        assert!(sql.contains("REFERENCES sales(legacy_id)") && sql.contains("REFERENCES items(legacy_id)"));
        assert!(conn.execute("INSERT INTO sale_items(sale_id,item_id,item_name,item_type,quantity,unit_price,line_total) VALUES (999,1,'x','ready_made',1,1,1)", []).is_err());
        // CASCADE: deleting the sale removes its lines
        conn.execute("DELETE FROM sales WHERE legacy_id = 1", []).unwrap();
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sale_items"), 0);
    }

    #[test]
    fn sales_checks_indexes_and_triggers_survive() {
        let conn = sales_migrated_with_data();
        for name in [
            "idx_sales_waiter",
            "idx_sales_created_at",
            "idx_sales_settled",
            "idx_sales_reversed",
            "trg_sales_updated_at",
            "trg_closed_month_sale_insert",
            "trg_closed_month_sale_financial_update",
            "trg_closed_month_sale_delete",
            "trg_sales_legacy_id",
        ] {
            assert_eq!(count(&conn, &format!("SELECT COUNT(*) FROM sqlite_master WHERE name = '{name}'")), 1, "{name} missing");
        }
        let waiter: String = conn.query_row("SELECT id FROM waiters LIMIT 1", [], |r| r.get(0)).unwrap();
        assert!(conn.execute("INSERT INTO sales(waiter_id,payment_method) VALUES (?1,'bitcoin')", [&waiter]).is_err());
        conn.execute("UPDATE sales SET updated_at = '2000-01-01 00:00:00' WHERE legacy_id = 2", []).unwrap();
        assert_ne!(
            conn.query_row::<String, _, _>("SELECT updated_at FROM sales WHERE legacy_id = 2", [], |r| r.get(0)).unwrap(),
            "2000-01-01 00:00:00"
        );
        // closed-month guards still fire on the rebuilt table; settlement is still allowed
        conn.execute("INSERT INTO raw_material_month_closings(period_month,status,closed_at) VALUES ('2025-10-01','closed',datetime('now'))", []).unwrap();
        assert!(conn.execute("INSERT INTO sales(waiter_id,total_amount,created_at) VALUES (?1,5,'2025-10-08 00:00:00')", [&waiter]).is_err());
        assert!(conn.execute("UPDATE sales SET total_amount = 61 WHERE legacy_id = 1", []).is_err());
        assert!(conn.execute("UPDATE sales SET is_reversed = 1 WHERE legacy_id = 1", []).is_err());
        assert!(conn.execute("DELETE FROM sales WHERE legacy_id = 1", []).is_err());
        conn.execute("UPDATE sales SET is_settled = 1 WHERE legacy_id = 2", []).unwrap();
        conn.execute("INSERT INTO sales(waiter_id,total_amount,created_at) VALUES (?1,5,'2025-11-08 00:00:00')", [&waiter]).unwrap();
    }

    #[test]
    fn new_sales_get_a_default_uuid_the_next_legacy_id_and_can_carry_sync_columns() {
        let conn = sales_migrated_with_data();
        let waiter: String = conn.query_row("SELECT id FROM waiters LIMIT 1", [], |r| r.get(0)).unwrap();
        conn.execute("INSERT INTO sales(waiter_id,total_amount) VALUES (?1,7)", [&waiter]).unwrap();
        conn.execute("INSERT INTO sales(id,waiter_id,total_amount,restaurant_id,device_id) VALUES ('explicit-id',?1,8,'r1','d1')", [&waiter]).unwrap();
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sales WHERE length(id) = 36"), 3);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sales WHERE id = 'explicit-id' AND restaurant_id = 'r1' AND device_id = 'd1'"), 1);
        assert_eq!(count(&conn, "SELECT legacy_id FROM sales WHERE total_amount = 7"), 3);
        assert_eq!(count(&conn, "SELECT legacy_id FROM sales WHERE id = 'explicit-id'"), 4);
    }

    #[test]
    fn a_sale_with_a_missing_waiter_rolls_the_whole_migration_back() {
        let conn = fresh_before(SALES);
        conn.execute_batch(
            "INSERT INTO waiters(full_name) VALUES ('Ann');
             INSERT INTO sales(waiter_id,total_amount) VALUES ((SELECT legacy_id FROM waiters),10);
             PRAGMA foreign_keys = OFF;
             UPDATE sales SET waiter_id = 999;
             PRAGMA foreign_keys = ON;",
        )
        .unwrap();
        assert!(run_list(&conn, &MIGRATIONS[..=position(SALES)]).is_err());
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sales"), 1);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sqlite_master WHERE name = 'sale_id_map'"), 0);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM pragma_table_info('sales') WHERE name = 'legacy_id'"), 0);
    }

    #[test]
    fn empty_sales_table_migrates_and_full_list_is_idempotent() {
        let conn = fresh_before(SALES);
        run_list(&conn, &MIGRATIONS[..=position(SALES)]).unwrap();
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sales"), 0);
        crate::database::migrations::run(&conn).unwrap();
        crate::database::migrations::run(&conn).unwrap();
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM pragma_foreign_key_check"), 0);
        assert!(MIGRATIONS.iter().any(|m| m.name == SALES));
    }

    // ---- 025 sale items ----

    const SALE_ITEMS: &str = "025_sale_items_uuid";

    fn sale_items_migrated_with_data() -> Connection {
        let conn = fresh_before(SALE_ITEMS);
        conn.execute_batch(
            "INSERT INTO waiters(full_name) VALUES ('Ann');
             INSERT INTO items(name,type,purchase_cost,selling_price) VALUES ('Cola','ready_made',0.5,2.0),('Steak','cookable',NULL,9.0);
             INSERT INTO sales(waiter_id,total_amount,total_cost,created_at) VALUES
               ((SELECT id FROM waiters),0,0,'2025-10-05 08:00:00'),((SELECT id FROM waiters),0,0,'2025-10-06 08:00:00');
             INSERT INTO sale_items(sale_id,item_id,item_name,item_type,quantity,unit_price,unit_cost,line_total,line_cost,created_at) VALUES
               (1,1,'Cola','ready_made',3,2.0,0.5,6.0,1.5,'2025-10-05 08:00:01'),
               (1,2,'Steak','cookable',1,9.0,NULL,9.0,0,'2025-10-05 08:00:02'),
               (2,1,'Cola','ready_made',2,2.0,0.5,4.0,1.0,'2025-10-06 08:00:01');",
        )
        .unwrap();
        run_list(&conn, &MIGRATIONS[..=position(SALE_ITEMS)]).unwrap();
        conn
    }

    #[test]
    fn sale_items_become_uuids_and_keep_their_data_and_totals() {
        let conn = sale_items_migrated_with_data();
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sale_items"), 3);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sale_items WHERE length(id) = 36 AND length(sale_id) = 36 AND length(item_id) = 36"), 3);
        assert_eq!(count(&conn, "SELECT COUNT(DISTINCT id) FROM sale_items"), 3);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sqlite_master WHERE name = 'sale_item_id_map'"), 0);
        assert_eq!(count(&conn, "SELECT CAST(SUM(line_total) AS INTEGER) FROM sale_items"), 19);
        assert_eq!(count(&conn, "SELECT CAST(SUM(line_cost) * 10 AS INTEGER) FROM sale_items"), 25);
        assert_eq!(count(&conn, "SELECT SUM(quantity) FROM sale_items"), 6);
        let (name, ty, cost, created): (String, String, Option<f64>, String) = conn
            .query_row("SELECT item_name,item_type,unit_cost,created_at FROM sale_items WHERE item_name='Steak'", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap();
        assert_eq!((name.as_str(), ty.as_str(), cost, created.as_str()), ("Steak", "cookable", None, "2025-10-05 08:00:02"));
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sale_items WHERE restaurant_id IS NULL AND device_id IS NULL AND deleted_at IS NULL"), 3);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM pragma_foreign_key_check"), 0);
    }

    #[test]
    fn sale_and_item_ids_are_remapped_to_the_right_uuids() {
        let conn = sale_items_migrated_with_data();
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sale_items si JOIN sales s ON s.id = si.sale_id WHERE s.legacy_id = 1"), 2);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sale_items si JOIN sales s ON s.id = si.sale_id WHERE s.legacy_id = 2"), 1);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sale_items si JOIN items i ON i.id = si.item_id WHERE i.name = si.item_name"), 3);
    }

    #[test]
    fn foreign_keys_cascade_and_restrict() {
        let conn = sale_items_migrated_with_data();
        assert!(conn.execute("INSERT INTO sale_items(sale_id,item_id,item_name,item_type,quantity,unit_price,line_total) VALUES ('nope',(SELECT id FROM items LIMIT 1),'x','ready_made',1,1,1)", []).is_err());
        assert!(conn.execute("INSERT INTO sale_items(sale_id,item_id,item_name,item_type,quantity,unit_price,line_total) VALUES ((SELECT id FROM sales LIMIT 1),'nope','x','ready_made',1,1,1)", []).is_err());
        assert!(conn.execute("DELETE FROM items WHERE name = 'Cola'", []).is_err(), "sold items cannot be deleted");
        conn.execute("DELETE FROM sales WHERE legacy_id = 1", []).unwrap();
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sale_items"), 1);
    }

    #[test]
    fn sale_item_checks_and_indexes_survive() {
        let conn = sale_items_migrated_with_data();
        for name in ["idx_sale_items_sale", "idx_sale_items_item"] {
            assert_eq!(count(&conn, &format!("SELECT COUNT(*) FROM sqlite_master WHERE name = '{name}'")), 1, "{name} missing");
        }
        let (sale, item): (String, String) = conn.query_row("SELECT id, (SELECT id FROM items LIMIT 1) FROM sales LIMIT 1", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert!(conn.execute("INSERT INTO sale_items(sale_id,item_id,item_name,item_type,quantity,unit_price,line_total) VALUES (?1,?2,'x','ready_made',0,1,1)", [&sale, &item]).is_err());
        assert!(conn.execute("INSERT INTO sale_items(sale_id,item_id,item_name,item_type,quantity,unit_price,line_total) VALUES (?1,?2,'x','weird',1,1,1)", [&sale, &item]).is_err());
    }

    #[test]
    fn the_sales_and_items_bridges_end_with_025() {
        let conn = sale_items_migrated_with_data();
        for name in ["trg_sales_legacy_id", "trg_items_legacy_id"] {
            assert_eq!(count(&conn, &format!("SELECT COUNT(*) FROM sqlite_master WHERE name = '{name}'")), 0, "{name} should be gone");
        }
        // the legacy_id columns stay; new rows simply get NULL
        conn.execute("INSERT INTO items(name,type,purchase_cost,selling_price) VALUES ('Tea','ready_made',0.1,1.0)", []).unwrap();
        conn.execute("INSERT INTO sales(waiter_id,total_amount) VALUES ((SELECT id FROM waiters),1)", []).unwrap();
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM items WHERE name='Tea' AND legacy_id IS NULL"), 1);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sales WHERE total_amount=1 AND legacy_id IS NULL"), 1);
        // P1-47: the waiters bridge is gone too, so no bridge trigger is left at all
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sqlite_master WHERE name = 'trg_waiters_legacy_id'"), 0);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sqlite_master WHERE type = 'trigger' AND name LIKE 'trg\\_%\\_legacy\\_id' ESCAPE '\\'"), 0);
        conn.execute("INSERT INTO waiters(full_name) VALUES ('Newbie')", []).unwrap();
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM waiters WHERE full_name='Newbie' AND legacy_id IS NULL AND length(id) = 36"), 1);
        // old waiters keep the legacy id they had
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM waiters WHERE legacy_id IS NOT NULL"), 1);
    }

    #[test]
    fn new_sale_items_get_a_default_uuid_and_can_carry_sync_columns() {
        let conn = sale_items_migrated_with_data();
        conn.execute("INSERT INTO sale_items(sale_id,item_id,item_name,item_type,quantity,unit_price,line_total) VALUES ((SELECT id FROM sales LIMIT 1),(SELECT id FROM items LIMIT 1),'x','ready_made',1,1,1)", []).unwrap();
        conn.execute("INSERT INTO sale_items(id,sale_id,item_id,item_name,item_type,quantity,unit_price,line_total,restaurant_id,device_id) VALUES ('explicit-id',(SELECT id FROM sales LIMIT 1),(SELECT id FROM items LIMIT 1),'y','ready_made',1,1,1,'r1','d1')", []).unwrap();
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sale_items WHERE length(id) = 36"), 4);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sale_items WHERE id = 'explicit-id' AND restaurant_id = 'r1' AND device_id = 'd1'"), 1);
    }

    #[test]
    fn a_line_with_a_missing_item_rolls_the_whole_migration_back() {
        let conn = fresh_before(SALE_ITEMS);
        conn.execute_batch(
            "INSERT INTO waiters(full_name) VALUES ('Ann');
             INSERT INTO items(name,type,purchase_cost,selling_price) VALUES ('Cola','ready_made',0.5,2.0);
             INSERT INTO sales(waiter_id,total_amount) VALUES ((SELECT id FROM waiters),2);
             INSERT INTO sale_items(sale_id,item_id,item_name,item_type,quantity,unit_price,line_total) VALUES (1,1,'Cola','ready_made',1,2,2);
             PRAGMA foreign_keys = OFF;
             UPDATE sale_items SET item_id = 999;
             PRAGMA foreign_keys = ON;",
        )
        .unwrap();
        assert!(run_list(&conn, &MIGRATIONS[..=position(SALE_ITEMS)]).is_err());
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sale_items"), 1);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sqlite_master WHERE name = 'sale_item_id_map'"), 0);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sqlite_master WHERE name = 'trg_sales_legacy_id'"), 1);
    }

    #[test]
    fn empty_sale_items_table_migrates_and_full_list_is_idempotent() {
        let conn = fresh_before(SALE_ITEMS);
        run_list(&conn, &MIGRATIONS[..=position(SALE_ITEMS)]).unwrap();
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sale_items"), 0);
        crate::database::migrations::run(&conn).unwrap();
        crate::database::migrations::run(&conn).unwrap();
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM pragma_foreign_key_check"), 0);
        assert!(MIGRATIONS.iter().any(|m| m.name == SALE_ITEMS));
    }

    // ---- 026 users ----

    #[test]
    fn users_become_uuids_and_sales_follow_even_in_a_closed_month() {
        let conn = fresh_before("026_users_uuid");
        conn.execute_batch(
            "INSERT INTO users(username,password_hash,full_name,failed_login_attempts) VALUES ('admin','h','Admin',2);
             INSERT INTO waiters(full_name) VALUES ('W');
             INSERT INTO sales(waiter_id,user_id,total_amount,created_at,updated_at)
               SELECT w.id, u.id, 60, '2026-09-10 09:00:00', '2026-09-10 09:00:00' FROM waiters w, users u;
             INSERT INTO raw_material_month_closings(period_month,status,closed_at) VALUES ('2026-09-01','closed','2026-10-01 05:00:00');",
        )
        .unwrap();
        crate::database::migrations::run(&conn).unwrap();
        crate::database::migrations::run(&conn).unwrap();

        assert_eq!(count(&conn, "SELECT length(id) FROM users"), 36);
        assert_eq!(count(&conn, "SELECT failed_login_attempts FROM users"), 2);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sales s JOIN users u ON u.id = s.user_id"), 1);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sales WHERE updated_at = '2026-09-10 09:00:00'"), 1);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM pragma_foreign_key_check"), 0);
        // The closed-month guard survived the rebuild.
        assert!(conn.execute("UPDATE sales SET total_amount = 1", []).is_err());
    }
}
