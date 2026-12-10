//! Integer-money migrations (P1-54..P1-58).
//!
//! Money columns change from `REAL` (decimal amounts, e.g. 19.99) to
//! `INTEGER` minor units (e.g. 1999 at scale 100). One helper does the work
//! for any table: `convert_money_columns`. Each migration below is a thin call
//! to it, so P1-55..P1-58 only add a table name and its column list.
//!
//! The conversion uses the same rule as `money::checked_to_minor_with_scale`
//! (multiply by the scale, nudge by 1e-9 away from zero, round half away from
//! zero), done in SQL so it runs inside the migration's savepoint.
//! `settings.currency_scale` (migration 014) gives the scale; it must not be
//! changed after the first money table is converted.

use super::rebuild::{index_and_trigger_sql, rebuild_table, TableRebuild};
use crate::errors::{AppError, AppResult};
use rusqlite::Connection;

/// 2^53: the largest scaled value that is still exact.
const MAX_EXACT_SQL: &str = "9007199254740992.0";

/// Scale used for the conversion: `settings.currency_scale`, or 100 when the
/// settings row does not exist yet (fresh install, before first-run setup).
fn currency_scale(conn: &Connection) -> AppResult<i64> {
    let scale: Option<i64> = conn
        .query_row("SELECT currency_scale FROM settings WHERE id = 1", [], |r| r.get(0))
        .map(Some)
        .or_else(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => Ok(None),
            other => Err(other),
        })?;
    let scale = scale.unwrap_or(crate::money::DEFAULT_SCALE);
    if matches!(scale, 1 | 10 | 100 | 1000) {
        Ok(scale)
    } else {
        Err(AppError::Internal(format!("money migration: unsupported currency_scale {scale}")))
    }
}

/// SQL that turns the REAL expression `expr` into integer minor units.
/// NULL stays NULL. `scale` is one of the validated literals 1/10/100/1000.
fn to_minor_sql(expr: &str, scale: i64) -> String {
    format!(
        "CASE WHEN {expr} IS NULL THEN NULL ELSE CAST(ROUND({expr} * {scale} + \
         CASE WHEN {expr} < 0 THEN -1e-9 ELSE 1e-9 END) AS INTEGER) END"
    )
}

/// Rebuilds `table` with every column in `money_columns` changed from `REAL`
/// to `INTEGER` and its values converted to minor units. All other columns,
/// constraints, indexes and triggers are kept as they are.
///
/// Fails (and the migration rolls back) if a money column holds text or a
/// value too large to represent exactly, if a column is not declared `REAL`
/// in the table's `CREATE TABLE` text, or if the row count changes.
/// Run it from a migration registered with `foreign_keys_off: true`.
pub(crate) fn convert_money_columns(conn: &Connection, table: &str, money_columns: &[&str]) -> AppResult<usize> {
    let scale = currency_scale(conn)?;

    for col in money_columns {
        let bad_type: i64 = conn.query_row(
            &format!("SELECT COUNT(*) FROM \"{table}\" WHERE typeof(\"{col}\") NOT IN ('real','integer','null')"),
            [],
            |r| r.get(0),
        )?;
        if bad_type > 0 {
            return Err(AppError::Internal(format!(
                "money migration: {bad_type} row(s) in {table}.{col} hold text, not a number"
            )));
        }
        let too_big: i64 = conn.query_row(
            &format!("SELECT COUNT(*) FROM \"{table}\" WHERE abs(\"{col}\" * {scale}) >= {MAX_EXACT_SQL}"),
            [],
            |r| r.get(0),
        )?;
        if too_big > 0 {
            return Err(AppError::Internal(format!(
                "money migration: {too_big} row(s) in {table}.{col} are too large to store in minor units"
            )));
        }
    }

    // New CREATE TABLE text: only the declared type of the money columns changes.
    let create_sql: String = conn.query_row(
        "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = ?1",
        [table],
        |r| r.get(0),
    )?;
    let mut edited = create_sql.clone();
    for col in money_columns {
        let before = format!("{col} REAL");
        if !edited.contains(&before) {
            return Err(AppError::Internal(format!("money migration: {table}.{col} is not declared REAL")));
        }
        edited = edited.replacen(&before, &format!("{col} INTEGER"), 1);
    }
    let (open, close) = match (edited.find('('), edited.rfind(')')) {
        (Some(o), Some(c)) if o < c => (o, c),
        _ => return Err(AppError::Internal(format!("money migration: cannot read CREATE TABLE text of {table}"))),
    };
    let columns_sql = &edited[open + 1..close];

    let names: Vec<String> = {
        let mut stmt = conn.prepare("SELECT name FROM pragma_table_info(?1) ORDER BY cid")?;
        let rows = stmt.query_map([table], |r| r.get(0))?;
        rows.collect::<Result<_, _>>()?
    };
    let exprs: Vec<String> = names
        .iter()
        .map(|n| {
            let plain = format!("old.\"{n}\"");
            if money_columns.contains(&n.as_str()) {
                to_minor_sql(&plain, scale)
            } else {
                plain
            }
        })
        .collect();
    let copy: Vec<(&str, &str)> = names.iter().zip(exprs.iter()).map(|(n, e)| (n.as_str(), e.as_str())).collect();

    let after_sql = index_and_trigger_sql(conn, table)?;
    rebuild_table(conn, &TableRebuild { table, columns_sql, copy: &copy, joins_sql: "", after_sql: &after_sql })
}

/// 027 (P1-54): `items.purchase_cost` and `items.selling_price` become INTEGER
/// minor units. `purchase_cost` stays NULL for cookable items; the
/// ready_made/cookable CHECK, the category foreign key, indexes and the
/// updated_at trigger are kept.
///
/// Until P1-59..P1-68 the Rust services and the UI still treat these values as
/// decimal amounts, so prices read 100x too large (at scale 100).
pub(crate) fn items_money_to_minor(conn: &Connection) -> AppResult<()> {
    convert_money_columns(conn, "items", &["purchase_cost", "selling_price"])?;
    Ok(())
}

/// 028 (P1-55): `sales.total_amount/total_cost/total_profit` and
/// `sale_items.unit_price/unit_cost/line_total/line_cost` become INTEGER minor
/// units. `unit_cost` stays NULL for cookable lines. Indexes, triggers
/// (updated_at, closed-month guards) and foreign keys are kept.
///
/// Until P1-59..P1-68 the checkout code and the UI still write and read these
/// columns as decimal amounts.
pub(crate) fn sales_money_to_minor(conn: &Connection) -> AppResult<()> {
    convert_money_columns(conn, "sales", &["total_amount", "total_cost", "total_profit"])?;
    convert_money_columns(conn, "sale_items", &["unit_price", "unit_cost", "line_total", "line_cost"])?;
    Ok(())
}

/// 029 (P1-56): `raw_material_purchases.unit_cost` and `total_cost` become
/// INTEGER minor units. `quantity` stays REAL (it is a stock amount, not
/// money). `total_cost` is stored separately from `unit_cost`, so purchase
/// totals stay exact even when a unit cost has fractions of a minor unit
/// (it is rounded to the nearest minor unit here). The quantity/unit_cost
/// CHECKs, indexes and the closed-month guard triggers are kept.
pub(crate) fn purchases_money_to_minor(conn: &Connection) -> AppResult<()> {
    convert_money_columns(conn, "raw_material_purchases", &["unit_cost", "total_cost"])?;
    Ok(())
}

/// 030 (P1-57): `expenses.amount` becomes INTEGER minor units. The
/// `amount > 0` CHECK, indexes and the updated_at / closed-month guard
/// triggers are kept. An amount that rounds to 0 minor units (e.g. 0.004 at
/// scale 100) would break that CHECK, so the migration stops and rolls back
/// instead of changing the data silently.
pub(crate) fn expenses_money_to_minor(conn: &Connection) -> AppResult<()> {
    convert_money_columns(conn, "expenses", &["amount"])?;
    Ok(())
}

/// 031 (P1-58): the money values of `raw_material_month_closing_lines`
/// (`opening_value`, `purchased_value`, `closing_value`) become INTEGER minor
/// units. The `*_quantity` columns stay REAL (stock amounts). `closing_value`
/// stays NULL while a line has no count. All CHECKs (including the
/// quantity/value NULL pairing), the UNIQUE key, indexes and the guard
/// triggers are kept.
///
/// After this migration no money column is REAL any more; the only REAL
/// columns left are stock quantities.
pub(crate) fn month_closing_money_to_minor(conn: &Connection) -> AppResult<()> {
    convert_money_columns(
        conn,
        "raw_material_month_closing_lines",
        &["opening_value", "purchased_value", "closing_value"],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::migrations::{run_list, MIGRATIONS};

    const ITEMS: &str = "027_items_money";

    fn count(conn: &Connection, sql: &str) -> i64 {
        conn.query_row(sql, [], |r| r.get(0)).unwrap()
    }

    fn position(name: &str) -> usize {
        MIGRATIONS.iter().position(|m| m.name == name).expect("migration is registered")
    }

    /// Database with every migration before 027 applied and foreign keys ON.
    fn before_items() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON").unwrap();
        run_list(&conn, &MIGRATIONS[..position(ITEMS)]).unwrap();
        conn
    }

    fn migrate(conn: &Connection) {
        run_list(conn, &MIGRATIONS[..=position(ITEMS)]).unwrap();
    }

    fn seed_items(conn: &Connection) {
        conn.execute_batch(
            "INSERT INTO items(id,name,type,purchase_cost,selling_price) VALUES
               ('i-cola','Cola','ready_made',0.5,2.0),
               ('i-water','Water','ready_made',19.99,33.33),
               ('i-edge','Edge','ready_made',1.005,2.675),
               ('i-free','Freebie','ready_made',0,0),
               ('i-steak','Steak',  'cookable',NULL,250.75);",
        )
        .unwrap();
    }

    fn price(conn: &Connection, id: &str) -> (Option<i64>, i64) {
        conn.query_row("SELECT purchase_cost, selling_price FROM items WHERE id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
    }

    #[test]
    fn prices_become_minor_units_and_costs_stay_null() {
        let conn = before_items();
        seed_items(&conn);
        migrate(&conn);

        assert_eq!(price(&conn, "i-cola"), (Some(50), 200));
        assert_eq!(price(&conn, "i-water"), (Some(1999), 3333));
        assert_eq!(price(&conn, "i-free"), (Some(0), 0));
        assert_eq!(price(&conn, "i-steak"), (None, 25075));
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM items"), 5);
    }

    #[test]
    fn rounding_matches_money_rs() {
        let conn = before_items();
        seed_items(&conn);
        migrate(&conn);
        // The same inputs go through money::to_minor.
        for (id, cost, sell) in [("i-edge", 1.005, 2.675), ("i-water", 19.99, 33.33)] {
            let (c, s) = price(&conn, id);
            assert_eq!(c, Some(crate::money::to_minor(cost)));
            assert_eq!(s, crate::money::to_minor(sell));
        }
        assert_eq!(price(&conn, "i-edge"), (Some(101), 268));
    }

    #[test]
    fn columns_are_integer_and_other_columns_are_kept() {
        let conn = before_items();
        seed_items(&conn);
        conn.execute("UPDATE items SET is_active = 0, category_id = NULL WHERE id = 'i-cola'", []).unwrap();
        let created: String = conn.query_row("SELECT created_at FROM items WHERE id='i-cola'", [], |r| r.get(0)).unwrap();
        migrate(&conn);

        for col in ["purchase_cost", "selling_price"] {
            let ty: String = conn
                .query_row("SELECT type FROM pragma_table_info('items') WHERE name = ?1", [col], |r| r.get(0))
                .unwrap();
            assert_eq!(ty, "INTEGER");
            assert_eq!(count(&conn, &format!("SELECT COUNT(*) FROM items WHERE typeof({col}) = 'real'")), 0);
        }
        assert_eq!(count(&conn, "SELECT is_active FROM items WHERE id='i-cola'"), 0);
        let kept: String = conn.query_row("SELECT created_at FROM items WHERE id='i-cola'", [], |r| r.get(0)).unwrap();
        assert_eq!(kept, created);
    }

    #[test]
    fn constraints_indexes_and_children_survive() {
        let conn = before_items();
        seed_items(&conn);
        conn.execute_batch(
            "INSERT INTO waiters(id,full_name) VALUES ('w1','W');
             INSERT INTO sales(id,waiter_id,total_amount) VALUES ('s1','w1',2);
             INSERT INTO sale_items(id,sale_id,item_id,item_name,item_type,quantity,unit_price,line_total)
               VALUES ('l1','s1','i-cola','Cola','ready_made',1,2.0,2.0);",
        )
        .unwrap();
        let before_idx = count(&conn, "SELECT COUNT(*) FROM sqlite_master WHERE tbl_name='items' AND type IN ('index','trigger') AND sql IS NOT NULL");
        migrate(&conn);

        // ready_made needs a cost, cookable must not have one.
        assert!(conn.execute("INSERT INTO items(name,type,purchase_cost,selling_price) VALUES ('Bad','ready_made',NULL,100)", []).is_err());
        assert!(conn.execute("INSERT INTO items(name,type,purchase_cost,selling_price) VALUES ('Bad2','cookable',100,100)", []).is_err());
        // Sold items still cannot be deleted; sale line keeps pointing at the item.
        assert!(conn.execute("DELETE FROM items WHERE id = 'i-cola'", []).is_err());
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sale_items l JOIN items i ON i.id = l.item_id"), 1);
        let after_idx = count(&conn, "SELECT COUNT(*) FROM sqlite_master WHERE tbl_name='items' AND type IN ('index','trigger') AND sql IS NOT NULL");
        assert_eq!(before_idx, after_idx);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM pragma_foreign_key_check"), 0);
    }

    #[test]
    fn other_scales_are_honoured() {
        for (scale, expected_sell) in [(1_i64, 3_i64), (10, 25), (1000, 2_500)] {
            let conn = before_items();
            conn.execute("INSERT OR IGNORE INTO settings(id) VALUES (1)", []).unwrap();
            conn.execute("UPDATE settings SET currency_scale = ?1 WHERE id = 1", [scale]).unwrap();
            conn.execute("INSERT INTO items(id,name,type,purchase_cost,selling_price) VALUES ('x','X','ready_made',1,2.5)", []).unwrap();
            migrate(&conn);
            assert_eq!(price(&conn, "x").1, expected_sell, "scale {scale}");
        }
    }

    #[test]
    fn empty_table_and_idempotent_full_run() {
        let conn = before_items();
        migrate(&conn);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM items"), 0);
        crate::database::migrations::run(&conn).unwrap();
        crate::database::migrations::run(&conn).unwrap();
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM pragma_foreign_key_check"), 0);
    }

    fn assert_rolled_back(conn: &Connection) {
        assert!(run_list(conn, &MIGRATIONS[..=position(ITEMS)]).is_err());
        // Nothing half-done: old REAL column and rows still there, 027 not recorded.
        let ty: String = conn.query_row("SELECT type FROM pragma_table_info('items') WHERE name='selling_price'", [], |r| r.get(0)).unwrap();
        assert_eq!(ty, "REAL");
        assert_eq!(count(conn, "SELECT COUNT(*) FROM items"), 2);
        assert_eq!(count(conn, &format!("SELECT COUNT(*) FROM schema_migrations WHERE filename = '{ITEMS}'")), 0);
    }

    #[test]
    fn oversized_price_aborts_and_rolls_back() {
        let conn = before_items();
        conn.execute_batch(
            "INSERT INTO items(id,name,type,purchase_cost,selling_price) VALUES ('ok','Ok','ready_made',1,2);
             INSERT INTO items(id,name,type,purchase_cost,selling_price) VALUES ('big','Big','ready_made',1,1e17);",
        )
        .unwrap();
        assert_rolled_back(&conn);
    }

    #[test]
    fn text_in_a_price_column_aborts_and_rolls_back() {
        let conn = before_items();
        conn.execute_batch(
            "INSERT INTO items(id,name,type,purchase_cost,selling_price) VALUES ('ok','Ok','ready_made',1,2);
             INSERT INTO items(id,name,type,purchase_cost,selling_price) VALUES ('txt','Txt','ready_made',1,'abc');",
        )
        .unwrap();
        assert_rolled_back(&conn);
    }

    const SALES: &str = "028_sales_money";

    fn before_sales() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON").unwrap();
        run_list(&conn, &MIGRATIONS[..position(SALES)]).unwrap();
        conn
    }

    fn migrate_sales(conn: &Connection) {
        run_list(conn, &MIGRATIONS[..=position(SALES)]).unwrap();
    }

    fn seed_sale(conn: &Connection) {
        conn.execute_batch(
            "INSERT INTO waiters(id,full_name) VALUES ('w1','W');
             INSERT INTO items(id,name,type,purchase_cost,selling_price) VALUES
               ('i-cola','Cola','ready_made',0.5,2.0),
               ('i-steak','Steak','cookable',NULL,250.75);
             INSERT INTO sales(id,waiter_id,total_quantity,total_amount,total_cost,total_profit)
               VALUES ('s1','w1',3,254.75,1.5,253.25);
             INSERT INTO sale_items(id,sale_id,item_id,item_name,item_type,quantity,unit_price,unit_cost,line_total,line_cost) VALUES
               ('l1','s1','i-cola','Cola','ready_made',2,2.0,0.5,4.0,1.0),
               ('l2','s1','i-steak','Steak','cookable',1,250.75,NULL,250.75,0);",
        )
        .unwrap();
    }

    #[test]
    fn sales_and_lines_become_minor_units() {
        let conn = before_sales();
        seed_sale(&conn);
        migrate_sales(&conn);

        let (a, c, p): (i64, i64, i64) = conn
            .query_row("SELECT total_amount,total_cost,total_profit FROM sales WHERE id='s1'", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap();
        assert_eq!((a, c, p), (25475, 150, 25325));

        let steak: (i64, Option<i64>, i64, i64) = conn
            .query_row("SELECT unit_price,unit_cost,line_total,line_cost FROM sale_items WHERE id='l2'", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap();
        assert_eq!(steak, (25075, None, 25075, 0));
        let cola: (i64, Option<i64>, i64, i64) = conn
            .query_row("SELECT unit_price,unit_cost,line_total,line_cost FROM sale_items WHERE id='l1'", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap();
        assert_eq!(cola, (200, Some(50), 400, 100));
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sale_items"), 2);
    }

    #[test]
    fn sales_columns_are_integer_and_structure_survives() {
        let conn = before_sales();
        seed_sale(&conn);
        let before = count(&conn, "SELECT COUNT(*) FROM sqlite_master WHERE tbl_name IN ('sales','sale_items') AND type IN ('index','trigger') AND sql IS NOT NULL");
        migrate_sales(&conn);

        for (table, cols) in [("sales", vec!["total_amount", "total_cost", "total_profit"]), ("sale_items", vec!["unit_price", "unit_cost", "line_total", "line_cost"])] {
            for col in cols {
                let ty: String = conn
                    .query_row("SELECT type FROM pragma_table_info(?1) WHERE name = ?2", [table, col], |r| r.get(0))
                    .unwrap();
                assert_eq!(ty, "INTEGER", "{table}.{col}");
            }
        }
        let after = count(&conn, "SELECT COUNT(*) FROM sqlite_master WHERE tbl_name IN ('sales','sale_items') AND type IN ('index','trigger') AND sql IS NOT NULL");
        assert_eq!(before, after);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM pragma_foreign_key_check"), 0);
        // Deleting a sale still cascades to its lines.
        conn.execute("DELETE FROM sales WHERE id = 's1'", []).unwrap();
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sale_items"), 0);
    }

    #[test]
    fn oversized_sale_total_aborts_and_rolls_back() {
        let conn = before_sales();
        conn.execute_batch(
            "INSERT INTO waiters(id,full_name) VALUES ('w1','W');
             INSERT INTO sales(id,waiter_id,total_amount) VALUES ('s1','w1',1e17);",
        )
        .unwrap();
        assert!(run_list(&conn, &MIGRATIONS[..=position(SALES)]).is_err());
        let ty: String = conn.query_row("SELECT type FROM pragma_table_info('sales') WHERE name='total_amount'", [], |r| r.get(0)).unwrap();
        assert_eq!(ty, "REAL");
        assert_eq!(count(&conn, &format!("SELECT COUNT(*) FROM schema_migrations WHERE filename = '{SALES}'")), 0);
    }

    const PURCHASES: &str = "029_purchases_money";

    fn before_purchases() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON").unwrap();
        run_list(&conn, &MIGRATIONS[..position(PURCHASES)]).unwrap();
        conn
    }

    fn migrate_purchases(conn: &Connection) {
        run_list(conn, &MIGRATIONS[..=position(PURCHASES)]).unwrap();
    }

    fn seed_purchases(conn: &Connection) {
        conn.execute_batch(
            "INSERT INTO raw_materials(id,name,unit) VALUES ('m1','Flour','kg');
             INSERT INTO raw_material_purchases(id,raw_material_id,quantity,unit_cost,total_cost,supplier)
               VALUES ('p1','m1',2.5,19.99,49.975,'Acme'),
                      ('p2','m1',10,0.5,5,NULL);",
        )
        .unwrap();
    }

    #[test]
    fn purchase_costs_become_minor_units_and_quantity_stays_real() {
        let conn = before_purchases();
        seed_purchases(&conn);
        migrate_purchases(&conn);

        let p1: (f64, i64, i64) = conn
            .query_row("SELECT quantity,unit_cost,total_cost FROM raw_material_purchases WHERE id='p1'", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap();
        assert_eq!(p1, (2.5, 1999, 4998));
        let p2: (f64, i64, i64) = conn
            .query_row("SELECT quantity,unit_cost,total_cost FROM raw_material_purchases WHERE id='p2'", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap();
        assert_eq!(p2, (10.0, 50, 500));

        let ty = |col: &str| -> String {
            conn.query_row("SELECT type FROM pragma_table_info('raw_material_purchases') WHERE name = ?1", [col], |r| r.get(0)).unwrap()
        };
        assert_eq!(ty("unit_cost"), "INTEGER");
        assert_eq!(ty("total_cost"), "INTEGER");
        assert_eq!(ty("quantity"), "REAL");
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM raw_material_purchases"), 2);
    }

    #[test]
    fn purchase_constraints_indexes_and_triggers_survive() {
        let conn = before_purchases();
        seed_purchases(&conn);
        let before = count(&conn, "SELECT COUNT(*) FROM sqlite_master WHERE tbl_name='raw_material_purchases' AND type IN ('index','trigger') AND sql IS NOT NULL");
        migrate_purchases(&conn);
        let after = count(&conn, "SELECT COUNT(*) FROM sqlite_master WHERE tbl_name='raw_material_purchases' AND type IN ('index','trigger') AND sql IS NOT NULL");
        assert_eq!(before, after);

        // quantity > 0 and unit_cost >= 0 still enforced.
        assert!(conn.execute("INSERT INTO raw_material_purchases(raw_material_id,quantity,unit_cost,total_cost) VALUES ('m1',0,100,0)", []).is_err());
        assert!(conn.execute("INSERT INTO raw_material_purchases(raw_material_id,quantity,unit_cost,total_cost) VALUES ('m1',1,-1,0)", []).is_err());
        // The material cannot be deleted while purchases reference it.
        assert!(conn.execute("DELETE FROM raw_materials WHERE id = 'm1'", []).is_err());
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM pragma_foreign_key_check"), 0);
    }

    #[test]
    fn text_in_a_purchase_cost_aborts_and_rolls_back() {
        let conn = before_purchases();
        conn.execute_batch(
            "INSERT INTO raw_materials(id,name,unit) VALUES ('m1','Flour','kg');
             INSERT INTO raw_material_purchases(id,raw_material_id,quantity,unit_cost,total_cost) VALUES ('p1','m1',1,'abc',1);",
        )
        .unwrap();
        assert!(run_list(&conn, &MIGRATIONS[..=position(PURCHASES)]).is_err());
        let ty: String = conn.query_row("SELECT type FROM pragma_table_info('raw_material_purchases') WHERE name='unit_cost'", [], |r| r.get(0)).unwrap();
        assert_eq!(ty, "REAL");
        assert_eq!(count(&conn, &format!("SELECT COUNT(*) FROM schema_migrations WHERE filename = '{PURCHASES}'")), 0);
    }

    const EXPENSES: &str = "030_expenses_money";

    fn before_expenses() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON").unwrap();
        run_list(&conn, &MIGRATIONS[..position(EXPENSES)]).unwrap();
        conn
    }

    fn migrate_expenses(conn: &Connection) {
        run_list(conn, &MIGRATIONS[..=position(EXPENSES)]).unwrap();
    }

    #[test]
    fn expense_amounts_become_minor_units() {
        let conn = before_expenses();
        conn.execute_batch(
            "INSERT INTO expenses(id,category,description,amount) VALUES
               ('e1','Rent','March',1500.5),
               ('e2','Other','Pens',3.335),
               ('e3','Utilities',NULL,0.01);",
        )
        .unwrap();
        migrate_expenses(&conn);

        let amount = |id: &str| -> i64 { conn.query_row("SELECT amount FROM expenses WHERE id = ?1", [id], |r| r.get(0)).unwrap() };
        assert_eq!(amount("e1"), 150050);
        assert_eq!(amount("e2"), 334);
        assert_eq!(amount("e3"), 1);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM expenses"), 3);
        let ty: String = conn.query_row("SELECT type FROM pragma_table_info('expenses') WHERE name='amount'", [], |r| r.get(0)).unwrap();
        assert_eq!(ty, "INTEGER");
        let desc: Option<String> = conn.query_row("SELECT description FROM expenses WHERE id='e1'", [], |r| r.get(0)).unwrap();
        assert_eq!(desc.as_deref(), Some("March"));
    }

    #[test]
    fn expense_check_indexes_and_triggers_survive() {
        let conn = before_expenses();
        conn.execute("INSERT INTO expenses(id,category,amount) VALUES ('e1','Rent',10)", []).unwrap();
        let before = count(&conn, "SELECT COUNT(*) FROM sqlite_master WHERE tbl_name='expenses' AND type IN ('index','trigger') AND sql IS NOT NULL");
        migrate_expenses(&conn);
        let after = count(&conn, "SELECT COUNT(*) FROM sqlite_master WHERE tbl_name='expenses' AND type IN ('index','trigger') AND sql IS NOT NULL");
        assert_eq!(before, after);
        assert!(conn.execute("INSERT INTO expenses(category,amount) VALUES ('Rent',0)", []).is_err());
        assert!(conn.execute("INSERT INTO expenses(category,amount) VALUES ('Rent',-5)", []).is_err());
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM pragma_foreign_key_check"), 0);
    }

    #[test]
    fn expense_that_rounds_to_zero_aborts_and_rolls_back() {
        let conn = before_expenses();
        conn.execute_batch(
            "INSERT INTO expenses(id,category,amount) VALUES ('ok','Rent',10);
             INSERT INTO expenses(id,category,amount) VALUES ('tiny','Other',0.004);",
        )
        .unwrap();
        assert!(run_list(&conn, &MIGRATIONS[..=position(EXPENSES)]).is_err());
        let ty: String = conn.query_row("SELECT type FROM pragma_table_info('expenses') WHERE name='amount'", [], |r| r.get(0)).unwrap();
        assert_eq!(ty, "REAL");
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM expenses"), 2);
        assert_eq!(count(&conn, &format!("SELECT COUNT(*) FROM schema_migrations WHERE filename = '{EXPENSES}'")), 0);
    }

    const CLOSING: &str = "031_month_closing_money";

    fn before_closing() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON").unwrap();
        run_list(&conn, &MIGRATIONS[..position(CLOSING)]).unwrap();
        conn
    }

    fn migrate_closing(conn: &Connection) {
        run_list(conn, &MIGRATIONS[..=position(CLOSING)]).unwrap();
    }

    fn seed_closing(conn: &Connection) {
        conn.execute_batch(
            "INSERT INTO raw_materials(id,name,unit) VALUES ('m1','Flour','kg'),('m2','Oil','l');
             INSERT INTO raw_material_month_closings(id,period_month) VALUES ('c1','2026-01-01');
             INSERT INTO raw_material_month_closing_lines(id,closing_id,raw_material_id,opening_quantity,opening_value,purchased_quantity,purchased_value,remaining_quantity,closing_value)
               VALUES ('l1','c1','m1',5,12.5,10,49.975,8.5,30.25),
                      ('l2','c1','m2',1,3,2,6.005,NULL,NULL);",
        )
        .unwrap();
    }

    #[test]
    fn closing_values_become_minor_units_and_quantities_stay_real() {
        let conn = before_closing();
        seed_closing(&conn);
        migrate_closing(&conn);

        let l1: (f64, i64, f64, i64, f64, i64) = conn
            .query_row(
                "SELECT opening_quantity,opening_value,purchased_quantity,purchased_value,remaining_quantity,closing_value FROM raw_material_month_closing_lines WHERE id='l1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
            )
            .unwrap();
        assert_eq!(l1, (5.0, 1250, 10.0, 4998, 8.5, 3025));
        // An uncounted line keeps NULL remaining/closing.
        let l2: (i64, i64, Option<f64>, Option<i64>) = conn
            .query_row(
                "SELECT opening_value,purchased_value,remaining_quantity,closing_value FROM raw_material_month_closing_lines WHERE id='l2'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!(l2, (300, 601, None, None));
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM raw_material_month_closing_lines"), 2);
    }

    #[test]
    fn closing_checks_unique_key_and_guards_survive() {
        let conn = before_closing();
        seed_closing(&conn);
        let before = count(&conn, "SELECT COUNT(*) FROM sqlite_master WHERE tbl_name='raw_material_month_closing_lines' AND type IN ('index','trigger') AND sql IS NOT NULL");
        migrate_closing(&conn);
        let after = count(&conn, "SELECT COUNT(*) FROM sqlite_master WHERE tbl_name='raw_material_month_closing_lines' AND type IN ('index','trigger') AND sql IS NOT NULL");
        assert_eq!(before, after);

        // UNIQUE(closing_id, raw_material_id), value >= 0 and the quantity/value pairing still hold.
        assert!(conn.execute("INSERT INTO raw_material_month_closing_lines(closing_id,raw_material_id) VALUES ('c1','m1')", []).is_err());
        conn.execute("INSERT INTO raw_materials(id,name,unit) VALUES ('m3','Salt','kg')", []).unwrap();
        assert!(conn.execute("INSERT INTO raw_material_month_closing_lines(closing_id,raw_material_id,opening_value) VALUES ('c1','m3',-1)", []).is_err());
        assert!(conn.execute("INSERT INTO raw_material_month_closing_lines(closing_id,raw_material_id,remaining_quantity,closing_value) VALUES ('c1','m3',1,NULL)", []).is_err());
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM pragma_foreign_key_check"), 0);
        // Deleting the closing still cascades to its lines.
        conn.execute("DELETE FROM raw_material_month_closings WHERE id='c1'", []).unwrap();
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM raw_material_month_closing_lines"), 0);
    }

    #[test]
    fn no_money_column_is_real_after_all_migrations() {
        let conn = before_closing();
        migrate_closing(&conn);
        let mut stmt = conn
            .prepare(
                "SELECT m.name || '.' || p.name FROM sqlite_master m, pragma_table_info(m.name) p
                 WHERE m.type = 'table' AND p.type = 'REAL' ORDER BY 1",
            )
            .unwrap();
        let real_columns: Vec<String> = stmt.query_map([], |r| r.get(0)).unwrap().collect::<Result<_, _>>().unwrap();
        // Only stock quantities may stay REAL.
        assert_eq!(
            real_columns,
            vec![
                "raw_material_month_closing_lines.opening_quantity",
                "raw_material_month_closing_lines.purchased_quantity",
                "raw_material_month_closing_lines.remaining_quantity",
                "raw_material_purchases.quantity",
            ]
        );
    }

    #[test]
    fn text_in_a_closing_value_aborts_and_rolls_back() {
        let conn = before_closing();
        conn.execute_batch(
            "INSERT INTO raw_materials(id,name,unit) VALUES ('m1','Flour','kg');
             INSERT INTO raw_material_month_closings(id,period_month) VALUES ('c1','2026-01-01');
             INSERT INTO raw_material_month_closing_lines(id,closing_id,raw_material_id,opening_value) VALUES ('l1','c1','m1','abc');",
        )
        .unwrap();
        assert!(run_list(&conn, &MIGRATIONS[..=position(CLOSING)]).is_err());
        let ty: String = conn.query_row("SELECT type FROM pragma_table_info('raw_material_month_closing_lines') WHERE name='opening_value'", [], |r| r.get(0)).unwrap();
        assert_eq!(ty, "REAL");
        assert_eq!(count(&conn, &format!("SELECT COUNT(*) FROM schema_migrations WHERE filename = '{CLOSING}'")), 0);
    }
}
