//! P3-38: two local SQLite databases and ONE real (scratch) PostgreSQL, sales on both, equal after
//! syncing. This is the end-to-end check of Phase 3: it uses the real `PostgresTransport` and the
//! real server functions (`push_changes`, `pull_changes`), not a fake.
//!
//! It needs a scratch database with `postgres/001..025` applied and TLS on, so it is `#[ignore]`d
//! and never runs in a plain `cargo test`. Run it on your PC (same variables as the manual connect
//! check in `postgres.rs`):
//!
//! ```text
//!   NATRA_TEST_PG_HOST=localhost NATRA_TEST_PG_PORT=5432 NATRA_TEST_PG_DB=natra_dev ^
//!   NATRA_TEST_PG_USER=natra_app_dev NATRA_TEST_PG_PASSWORD=... NATRA_TEST_PG_CA=path\to\ca.crt ^
//!   cargo test --lib sync::two_device_tests -- --ignored --nocapture
//! ```
//!
//! Every run makes a NEW restaurant (fresh ids), so runs never collide and nothing has to be
//! cleaned up first; the rows stay in the scratch database. Never point it at the real cloud
//! database.
//!
//! SCENARIO
//!   1. Device A sets up the restaurant (admin, waiter, category, 2 items) and syncs.
//!   2. Device B joins (adopts A's restaurant id) and syncs: it must now hold the same catalog and
//!      the admin account.
//!   3. Both work "offline": A records 3 sales, B records 2 (different items, one with 2 lines).
//!   4. Sync A, B, A, B (the second B pass picks up what A pushed after B's first pass).
//!   5. Both outboxes are empty and every synced table holds identical rows on both devices.
//!
//! The comparison helpers (`dump`, `dump_all`) also run without a server; two plain tests below
//! cover them.

use std::sync::Mutex;

use rusqlite::types::ValueRef;
use rusqlite::Connection;
use serde_json::{json, Map, Value};

use crate::database::Db;
use crate::database::migrations;
use crate::errors::AppResult;
use crate::models::item::ItemType;
use crate::models::PaymentMethod;
use crate::services::inventory_service::{self, NewItem};
use crate::services::sales_service::{self, CartLine, CheckoutRequest};
use crate::services::{auth_service, settings_service, waiter_service};

use super::bound::BoundTransport;
use super::cycle::run_cycle;
use super::manager::SyncReport;
use super::postgres::{ConnectParams, PostgresTransport};
use super::record::{is_local_only, SYNCABLE_TABLES};
use super::{join, queue};

// ---------------------------------------------------------------- helpers

pub(super) fn new_device() -> Db {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
    migrations::run(&conn).unwrap();
    settings_service::ensure_device_id(&conn).unwrap();
    settings_service::ensure_restaurant_id(&conn).unwrap();
    Db(Mutex::new(conn))
}

pub(super) fn ids_of(db: &Db) -> (String, String) {
    let conn = db.lock();
    let s = settings_service::get_settings(&conn).unwrap();
    (s.restaurant_id.expect("restaurant id"), s.device_id.expect("device id"))
}

/// One column value as JSON. Blobs do not occur in synced tables; they are shown as text length.
fn cell(value: ValueRef<'_>) -> Value {
    match value {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(i) => json!(i),
        ValueRef::Real(f) => json!(f),
        ValueRef::Text(t) => Value::String(String::from_utf8_lossy(t).into_owned()),
        ValueRef::Blob(b) => json!(format!("<blob {} bytes>", b.len())),
    }
}

/// Every row of `table`, ordered by id, without the columns that stay on one device.
pub(super) fn dump(conn: &Connection, table: &str) -> Vec<Value> {
    let mut stmt = conn.prepare(&format!("SELECT * FROM {table} ORDER BY id")).unwrap();
    let columns: Vec<String> = stmt.column_names().iter().map(|c| c.to_string()).collect();
    let rows = stmt
        .query_map([], |row| {
            let mut object = Map::new();
            for (i, column) in columns.iter().enumerate() {
                if is_local_only(table, column) {
                    continue;
                }
                object.insert(column.clone(), cell(row.get_ref(i)?));
            }
            Ok(Value::Object(object))
        })
        .unwrap();
    rows.map(|r| r.unwrap()).collect()
}

fn dump_all(db: &Db) -> Vec<(&'static str, Vec<Value>)> {
    let conn = db.lock();
    SYNCABLE_TABLES.iter().map(|t| (*t, dump(&conn, t))).collect()
}

pub(super) fn count(db: &Db, table: &str) -> i64 {
    let conn = db.lock();
    conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0)).unwrap()
}

pub(super) fn outbox_left(db: &Db) -> usize {
    let conn = db.lock();
    queue::pending(&conn, 100_000).unwrap().len()
}

pub(super) fn sell(db: &Db, waiter: &str, user: &str, lines: &[(&str, i64)]) -> String {
    let mut conn = db.lock();
    sales_service::checkout(
        &mut conn,
        CheckoutRequest {
            waiter_id: waiter.to_string(),
            user_id: Some(user.to_string()),
            payment_method: PaymentMethod::Cash,
            lines: lines.iter().map(|(id, q)| CartLine { item_id: id.to_string(), quantity: *q }).collect(),
            note: None,
        },
    )
    .unwrap()
    .sale
    .id
}

fn scratch_params() -> (ConnectParams, Vec<u8>) {
    let var = |k: &str| std::env::var(k).unwrap_or_else(|_| panic!("set {k} (see the top of this file)"));
    let params = ConnectParams {
        host: var("NATRA_TEST_PG_HOST"),
        port: var("NATRA_TEST_PG_PORT").parse().expect("NATRA_TEST_PG_PORT must be a number"),
        dbname: var("NATRA_TEST_PG_DB"),
        user: var("NATRA_TEST_PG_USER"),
        password: var("NATRA_TEST_PG_PASSWORD"),
    };
    let ca = std::fs::read(var("NATRA_TEST_PG_CA")).expect("read the CA file");
    (params, ca)
}

/// A fresh connection for this device, bound to its restaurant and device ids (like the app does).
pub(super) async fn connect(db: &Db) -> AppResult<BoundTransport> {
    let (params, ca) = scratch_params();
    let pg = PostgresTransport::connect(&params, &ca).await?;
    let (restaurant_id, device_id) = ids_of(db);
    Ok(BoundTransport::new(pg, restaurant_id, device_id))
}

/// One sync cycle for `db`; panics with the server's words when the cycle does not finish.
pub(super) async fn sync(db: &Db, name: &str) -> SyncReport {
    let transport = connect(db).await.unwrap_or_else(|e| panic!("{name} could not connect: {e}"));
    let report = run_cycle(db, &transport).await;
    assert!(report.ran, "{name}: the cycle did not run");
    assert!(report.error.is_none(), "{name}: the cycle failed: {:?}", report.error);
    assert_eq!(report.rejected, 0, "{name}: the server refused entries");
    println!("{name}: pushed {}, pulled {}, pending {}", report.pushed, report.pulled, report.pending);
    report
}

// ---------------------------------------------------------------- the end-to-end test

#[tokio::test]
#[ignore = "needs a scratch PostgreSQL with TLS and postgres/001..025 applied, see the top of this file"]
async fn two_devices_with_sales_on_both_end_up_equal() {
    // ---- 1. Device A sets up the restaurant and syncs.
    let a = new_device();
    let (admin_id, ann_id, cola_id, burger_id) = {
        let mut conn = a.lock();
        let admin = auth_service::initialize_admin(&mut conn, "owner", "correct horse", "The Owner").unwrap();
        let ann = waiter_service::create_waiter(&conn, "Ann", None, None).unwrap();
        let drinks = inventory_service::create_category(&conn, "Drinks", None).unwrap();
        let cola = inventory_service::create_item(&conn, NewItem {
            category_id: Some(drinks.id.clone()), name: "Cola".into(), item_type: ItemType::ReadyMade,
            purchase_cost: Some(50), selling_price: 200,
        }).unwrap();
        let burger = inventory_service::create_item(&conn, NewItem {
            category_id: None, name: "Burger".into(), item_type: ItemType::Cookable,
            purchase_cost: None, selling_price: 800,
        }).unwrap();
        (admin.id, ann.id, cola.id, burger.id)
    };
    let first = sync(&a, "A (setup)").await;
    assert!(first.pushed > 0, "A had nothing to send");
    assert_eq!(outbox_left(&a), 0);

    // ---- 2. Device B joins A's restaurant and downloads everything.
    let b = new_device();
    let (restaurant_a, device_a) = ids_of(&a);
    {
        let conn = b.lock();
        join::begin_join(&conn, &restaurant_a).unwrap();
    }
    let (restaurant_b, device_b) = ids_of(&b);
    assert_eq!(restaurant_a, restaurant_b, "B did not adopt A's restaurant id");
    assert_ne!(device_a, device_b, "the two devices must have different ids");
    sync(&b, "B (join)").await;
    assert_eq!(count(&b, "waiters"), 1, "B did not receive the waiter");
    assert_eq!(count(&b, "items"), 2, "B did not receive the items");
    assert_eq!(count(&b, "users"), 1, "B did not receive the admin account");

    // ---- 3. Both record sales while "offline" (no sync call in between).
    sell(&a, &ann_id, &admin_id, &[(&cola_id, 2)]);
    sell(&a, &ann_id, &admin_id, &[(&burger_id, 1), (&cola_id, 1)]);
    sell(&a, &ann_id, &admin_id, &[(&burger_id, 3)]);
    sell(&b, &ann_id, &admin_id, &[(&cola_id, 5)]);
    sell(&b, &ann_id, &admin_id, &[(&burger_id, 2), (&cola_id, 1)]);
    assert_eq!(count(&a, "sales"), 3);
    assert_eq!(count(&b, "sales"), 2);

    // ---- 4. Sync A, B, A, B.
    sync(&a, "A (pass 1)").await;
    sync(&b, "B (pass 1)").await;
    sync(&a, "A (pass 2)").await;
    sync(&b, "B (pass 2)").await;

    // ---- 5. Nothing left to send, and the data is identical.
    assert_eq!(outbox_left(&a), 0, "A still has unsent changes");
    assert_eq!(outbox_left(&b), 0, "B still has unsent changes");
    assert_eq!(count(&a, "sales"), 5, "A does not hold all 5 sales");
    assert_eq!(count(&b, "sales"), 5, "B does not hold all 5 sales");
    assert_eq!(count(&a, "sale_items"), count(&b, "sale_items"));

    let (da, db_) = (dump_all(&a), dump_all(&b));
    for ((table, rows_a), (_, rows_b)) in da.iter().zip(db_.iter()) {
        assert_eq!(rows_a, rows_b, "table {table} differs between the two devices");
    }

    // The totals the dashboard would show agree as well.
    let total = |db: &Db| -> f64 {
        let conn = db.lock();
        conn.query_row("SELECT COALESCE(SUM(total_amount), 0) FROM sales", [], |r| r.get(0)).unwrap()
    };
    assert_eq!(total(&a), total(&b));
}

// ---------------------------------------------------------------- tests that need no server

#[test]
fn dump_leaves_out_the_columns_that_stay_on_one_device() {
    let db = new_device();
    {
        let mut conn = db.lock();
        auth_service::initialize_admin(&mut conn, "owner", "correct horse", "The Owner").unwrap();
    }
    let conn = db.lock();
    let users = dump(&conn, "users");
    assert_eq!(users.len(), 1);
    let object = users[0].as_object().unwrap();
    assert!(!object.contains_key("failed_login_attempts"));
    assert!(!object.contains_key("locked_until"));
    assert!(object.contains_key("updated_at"));

    let settings = dump(&conn, "settings");
    assert_eq!(settings.len(), 1);
    let s = settings[0].as_object().unwrap();
    assert!(!s.contains_key("device_id") && !s.contains_key("sync_enabled") && !s.contains_key("sync_cursor"));
}

#[test]
fn two_fresh_devices_have_different_device_ids_and_dump_every_synced_table() {
    let (a, b) = (new_device(), new_device());
    assert_ne!(ids_of(&a).1, ids_of(&b).1);
    let tables: Vec<&str> = dump_all(&a).iter().map(|(t, _)| *t).collect();
    assert_eq!(tables, SYNCABLE_TABLES.to_vec());
}
