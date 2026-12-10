//! P1-93: an old-schema database (the sample, migrations 001-016) is upgraded by
//! the REAL startup path (`Db::init`: pre-migration backup + every migration +
//! id backfills) and must give the same business numbers afterwards.
//!
//! The expected numbers are `sample/sample_fingerprint.json`, written by
//! `scripts/fingerprint.py` from the OLD database. This test computes the same
//! sections from the NEW schema (UUID ids, integer minor units) and compares
//! them, then runs `PRAGMA foreign_key_check` and `integrity_check`.
//!
//! `sample/sample.db` is git-ignored (regenerate it with
//! `python3 scripts/make_sample_db.py sample/sample.db`). If the file is not
//! there the test says SKIPPED on stderr and passes, so a checkout without the
//! sample does not fail. Regenerate it first when you want this check to run.

use std::path::PathBuf;

use rusqlite::Connection;
use serde_json::{json, Map, Value};

use crate::database::Db;

const SCALE: f64 = 100.0;

fn project_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")
}

/// Minor units -> the major-unit number the fingerprint holds (exact: one
/// correctly rounded division, same double as the decimal text in the JSON).
fn major(minor: Option<i64>) -> f64 {
    minor.unwrap_or(0) as f64 / SCALE
}

fn one<T: rusqlite::types::FromSql>(conn: &Connection, sql: &str) -> T {
    conn.query_row(sql, [], |r| r.get(0)).unwrap_or_else(|e| panic!("{sql}: {e}"))
}

/// Rows of (text key, a, b, c) -> {key: [..]} in SQL order.
fn keyed(conn: &Connection, sql: &str, n_values: usize, f: impl Fn(&rusqlite::Row, usize) -> Value) -> Value {
    let mut stmt = conn.prepare(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    let mut rows = stmt.query([]).unwrap();
    let mut out = Map::new();
    while let Some(row) = rows.next().unwrap() {
        let key: String = row.get(0).unwrap();
        let values: Vec<Value> = (1..=n_values).map(|i| f(row, i)).collect();
        out.insert(key, if n_values == 1 { values.into_iter().next().unwrap() } else { Value::Array(values) });
    }
    Value::Object(out)
}

fn money(row: &rusqlite::Row, i: usize) -> Value {
    json!(major(row.get::<_, Option<i64>>(i).unwrap()))
}

fn money_or_null(row: &rusqlite::Row, i: usize) -> Value {
    match row.get::<_, Option<i64>>(i).unwrap() {
        Some(v) => json!(v as f64 / SCALE),
        None => Value::Null,
    }
}

/// The same sections `scripts/fingerprint.py` writes, from the new schema.
fn fingerprint(conn: &Connection) -> Value {
    let mut fp = Map::new();

    let mut counts = Map::new();
    for t in [
        "waiters", "categories", "items", "sales", "sale_items", "raw_materials", "raw_material_purchases",
        "expenses", "raw_material_month_closings", "raw_material_month_closing_lines", "raw_material_closing_audit",
    ] {
        let n: i64 = one(conn, &format!("SELECT count(*) FROM {t} WHERE deleted_at IS NULL"));
        counts.insert(t.to_string(), json!(n));
    }
    fp.insert("counts".into(), Value::Object(counts));

    let (amount, cost, profit, qty): (Option<i64>, Option<i64>, Option<i64>, Option<f64>) = conn
        .query_row(
            "SELECT sum(total_amount), sum(total_cost), sum(total_profit), sum(total_quantity)
             FROM sales WHERE is_reversed = 0 AND deleted_at IS NULL",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    fp.insert(
        "sales_totals".into(),
        json!({ "amount": major(amount), "cost": major(cost), "profit": major(profit), "qty": qty.unwrap_or(0.0) }),
    );
    let reversed: i64 = one(conn, "SELECT count(*) FROM sales WHERE is_reversed = 1 AND deleted_at IS NULL");
    fp.insert("reversed_sales".into(), json!(reversed));
    let lines: Option<i64> = one(conn, "SELECT sum(line_total) FROM sale_items WHERE deleted_at IS NULL");
    fp.insert("sale_lines_total".into(), json!(major(lines)));

    let sales_by_month = keyed(
        conn,
        "SELECT substr(created_at,1,7), sum(total_amount), sum(total_cost), sum(total_profit) FROM sales
         WHERE is_reversed = 0 AND deleted_at IS NULL GROUP BY 1 ORDER BY 1",
        3,
        money,
    );
    let purchases_by_month = keyed(
        conn,
        "SELECT substr(purchase_date,1,7), sum(total_cost) FROM raw_material_purchases
         WHERE deleted_at IS NULL GROUP BY 1 ORDER BY 1",
        1,
        money,
    );
    let expenses_by_month = keyed(
        conn,
        "SELECT substr(expense_date,1,7), sum(amount) FROM expenses WHERE deleted_at IS NULL GROUP BY 1 ORDER BY 1",
        1,
        money,
    );

    // purchases_by_material: [round(quantity, 2), total cost]
    let by_material = keyed(
        conn,
        "SELECT rm.name, sum(p.quantity), sum(p.total_cost) FROM raw_material_purchases p
         JOIN raw_materials rm ON rm.id = p.raw_material_id
         WHERE p.deleted_at IS NULL GROUP BY rm.name ORDER BY rm.name",
        2,
        |row, i| {
            if i == 1 {
                json!((row.get::<_, f64>(1).unwrap() * 100.0).round() / 100.0)
            } else {
                money(row, 2)
            }
        },
    );

    let receivables = keyed(
        conn,
        "SELECT w.full_name, coalesce(sum(s.total_amount), 0) FROM waiters w
         LEFT JOIN sales s ON s.waiter_id = w.id AND s.is_settled = 0 AND s.is_reversed = 0 AND s.deleted_at IS NULL
         WHERE w.deleted_at IS NULL GROUP BY w.full_name ORDER BY w.full_name",
        1,
        money,
    );
    let item_prices = keyed(
        conn,
        "SELECT name, selling_price, purchase_cost FROM items WHERE deleted_at IS NULL ORDER BY name",
        2,
        |row, i| if i == 1 { money(row, 1) } else { money_or_null(row, 2) },
    );
    let closings = keyed(
        conn,
        "SELECT c.period_month, c.status, sum(l.purchased_value), sum(l.closing_value)
         FROM raw_material_month_closings c JOIN raw_material_month_closing_lines l ON l.closing_id = c.id
         GROUP BY c.period_month ORDER BY 1",
        3,
        |row, i| if i == 1 { json!(row.get::<_, String>(1).unwrap()) } else { money(row, i) },
    );

    // profit after expenses and purchases, per month with sales (minor units, then /100).
    let mut profit_by_month = Map::new();
    for (month, v) in sales_by_month.as_object().unwrap() {
        let profit = v[2].as_f64().unwrap();
        let expenses = expenses_by_month.get(month).and_then(Value::as_f64).unwrap_or(0.0);
        let purchases = purchases_by_month.get(month).and_then(Value::as_f64).unwrap_or(0.0);
        profit_by_month.insert(month.clone(), json!(((profit - expenses - purchases) * 100.0).round() / 100.0));
    }

    fp.insert("sales_by_month".into(), sales_by_month);
    fp.insert("purchases_by_month".into(), purchases_by_month);
    fp.insert("expenses_by_month".into(), expenses_by_month);
    fp.insert("purchases_by_material".into(), by_material);
    fp.insert("receivables_by_waiter".into(), receivables);
    fp.insert("items_prices".into(), item_prices);
    fp.insert("closings".into(), closings);
    fp.insert("profit_after_expenses_and_purchases_by_month".into(), Value::Object(profit_by_month));
    Value::Object(fp)
}

/// Equal, with numbers allowed to differ by float noise only (1e-6), never by a cent.
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => (x.as_f64().unwrap() - y.as_f64().unwrap()).abs() < 1e-6,
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(p, q)| same(p, q)),
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).map_or(false, |w| same(v, w)))
        }
        _ => a == b,
    }
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("natra-upgrade-{tag}-{}", crate::ids::new_id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn sample_database_upgrades_with_identical_fingerprint() {
    let sample = project_root().join("sample").join("sample.db");
    let expected_path = project_root().join("sample").join("sample_fingerprint.json");
    if !sample.exists() {
        eprintln!("SKIPPED sample_database_upgrades_with_identical_fingerprint: {} not found (python3 scripts/make_sample_db.py sample/sample.db)", sample.display());
        return;
    }
    let expected: Value = serde_json::from_str(&std::fs::read_to_string(&expected_path).expect("sample_fingerprint.json")).unwrap();

    // Work on a COPY, in a temp folder (the pre-migration backup lands next to it).
    let dir = temp_dir("sample");
    let db_path = dir.join("natra.db");
    std::fs::copy(&sample, &db_path).unwrap();

    let db = Db::init(&db_path).expect("upgrading the old-schema sample failed");
    let conn = db.lock();

    let scale: i64 = one(&conn, "SELECT currency_scale FROM settings WHERE id = 1");
    assert_eq!(scale as f64, SCALE, "the fingerprint comparison assumes currency_scale 100");

    // The old database really was old: it had integer ids, now UUIDs.
    let id: String = one(&conn, "SELECT id FROM waiters ORDER BY legacy_id LIMIT 1");
    assert_eq!(id.len(), 36, "waiter ids are UUIDs after the upgrade");
    let money_type: String = one(&conn, "SELECT typeof(total_amount) FROM sales LIMIT 1");
    assert_eq!(money_type, "integer", "money is stored as integer minor units");

    let got = fingerprint(&conn);
    let mut bad = Vec::new();
    for (section, want) in expected.as_object().unwrap() {
        if !got.get(section).map_or(false, |g| same(g, want)) {
            bad.push(format!("{section}\n  expected: {want}\n  got:      {}", got.get(section).unwrap_or(&Value::Null)));
        }
    }
    for section in got.as_object().unwrap().keys() {
        assert!(expected.get(section).is_some(), "section {section} is not in sample_fingerprint.json");
    }
    assert!(bad.is_empty(), "fingerprint differs after the upgrade:\n{}", bad.join("\n"));

    let fk: Vec<String> = {
        let mut stmt = conn.prepare("PRAGMA foreign_key_check").unwrap();
        let rows = stmt.query_map([], |r| r.get::<_, String>(0)).unwrap();
        rows.map(|r| r.unwrap()).collect()
    };
    assert!(fk.is_empty(), "foreign_key_check found problems in: {fk:?}");
    let integrity: String = one(&conn, "PRAGMA integrity_check");
    assert_eq!(integrity, "ok");

    // The safety copy made before migrating exists and still holds the OLD data.
    let copy = std::fs::read_dir(dir.join("backups"))
        .expect("the pre-migration backups folder exists")
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .find(|p| p.file_name().map_or(false, |n| n.to_string_lossy().starts_with("pre-migration-")))
        .expect("a pre-migration copy was written");
    let old = Connection::open(&copy).unwrap();
    let waiters: i64 = one(&old, "SELECT count(*) FROM waiters");
    assert_eq!(waiters, 5, "the pre-migration copy still has the old data");
    let old_id_type: String = one(&old, "SELECT typeof(id) FROM waiters LIMIT 1");
    assert_eq!(old_id_type, "integer", "and the old integer ids");
    drop(old);

    drop(conn);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}
