//! P1-83: one whole business day of sample operations, and the exact outbox
//! it must leave behind. If a service gains or loses a hook, the totals here
//! change and this test says so.

use std::collections::BTreeMap;

use rusqlite::Connection;
use serde_json::Value;

use crate::database::migrations;
use crate::models::item::ItemType;
use crate::models::PaymentMethod;
use crate::services::inventory_service::{self, NewItem};
use crate::services::sales_service::{self, CartLine, CheckoutRequest};
use crate::services::{auth_service, financial_service, month_closing_service, raw_material_service, settings_service, waiter_service};
use crate::sync::queue::{self, QueueEntry};

fn db() -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
    migrations::run(&conn).unwrap();
    conn
}

fn outbox(conn: &Connection) -> Vec<QueueEntry> {
    queue::pending(conn, 1000).unwrap()
}

fn sale(conn: &mut Connection, waiter: &str, user: &str, lines: &[(&str, i64)]) -> String {
    sales_service::checkout(
        conn,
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

#[test]
fn a_full_day_of_sample_operations_queues_the_expected_rows() {
    let mut conn = db();

    // First-run setup, then a settings edit: 2 + 1.
    let admin = auth_service::initialize_admin(&mut conn, "admin", "supersecret", "Owner").unwrap();
    settings_service::update_general(&conn, "NATRA Grill", "ETB").unwrap();

    // Staff: 2 waiters inserted (Bob is deactivated at closing time, below): 2 + 1.
    let ann = waiter_service::create_waiter(&conn, "Ann", None, None).unwrap();
    let bob = waiter_service::create_waiter(&conn, "Bob", Some("0911"), None).unwrap();

    // Catalog: 1 category + 3 items inserted, 1 price edit, 1 deactivation: 1 + 3 + 2.
    let drinks = inventory_service::create_category(&conn, "Drinks", None).unwrap();
    let cola = inventory_service::create_item(&conn, NewItem {
        category_id: Some(drinks.id.clone()), name: "Cola".into(), item_type: ItemType::ReadyMade,
        purchase_cost: Some(50), selling_price: 200,
    }).unwrap();
    let burger = inventory_service::create_item(&conn, NewItem {
        category_id: None, name: "Burger".into(), item_type: ItemType::Cookable,
        purchase_cost: None, selling_price: 800,
    }).unwrap();
    let juice = inventory_service::create_item(&conn, NewItem {
        category_id: Some(drinks.id.clone()), name: "Juice".into(), item_type: ItemType::ReadyMade,
        purchase_cost: Some(100), selling_price: 300,
    }).unwrap();
    inventory_service::update_item_pricing(&conn, &cola.id, 250, Some(60)).unwrap();
    inventory_service::set_item_active(&conn, &juice.id, false).unwrap();

    // Stock: 2 materials, 2 purchases: 2 + 2.
    let meat = raw_material_service::create_raw_material(&conn, "Meat", "kg").unwrap();
    let oil = raw_material_service::create_raw_material(&conn, "Oil", "l").unwrap();
    raw_material_service::record_purchase(&conn, &meat.id, 5.0, 1200, Some("Butcher"), None).unwrap();
    raw_material_service::record_purchase(&conn, &oil.id, 3.0, 400, None, None).unwrap();

    // Expenses: 2.
    financial_service::create_expense(&conn, "Rent", None, 50_000, None, None).unwrap();
    financial_service::create_expense(&conn, "Electricity", Some("November"), 8_000, None, None).unwrap();

    // Sales: 3 sales + 4 lines = 7; one reversal = 1; one settlement of 2 open sales = 2.
    let sale1 = sale(&mut conn, &ann.id, &admin.id, &[(&cola.id, 2), (&burger.id, 1)]);
    let _sale2 = sale(&mut conn, &ann.id, &admin.id, &[(&cola.id, 1)]);
    let sale3 = sale(&mut conn, &bob.id, &admin.id, &[(&burger.id, 2)]);
    sales_service::reverse_sale(&conn, &sale3).unwrap();
    assert_eq!(waiter_service::settle_waiter(&conn, &ann.id).unwrap(), 2);
    waiter_service::set_waiter_active(&conn, &bob.id, false).unwrap(); // end of shift

    // Month closing: draft = header + 2 lines (3), close = 2 lines + header (3),
    // reopen = header + audit (2).
    conn.execute("UPDATE raw_material_purchases SET purchase_date = '2025-10-05 00:00:00'", []).unwrap();
    let remaining = vec![(meat.id.clone(), 1.0), (oil.id.clone(), 1.0)];
    month_closing_service::save_draft(&mut conn, "2025-10-01", &remaining).unwrap();
    month_closing_service::close_month(&mut conn, "2025-10-01").unwrap();
    month_closing_service::reopen_month(&mut conn, "2025-10-01", "Recount needed").unwrap();

    // Things that must NOT add rows: failed logins, per-device settings, refused writes.
    let before_noise = outbox(&conn).len();
    for _ in 0..3 {
        assert!(auth_service::login(&conn, "admin", "wrong-password").is_err());
    }
    settings_service::set_backup_enabled(&conn, false).unwrap();
    settings_service::enable_sync(&conn).unwrap();
    assert!(financial_service::create_expense(&conn, "Nothing", None, 0, None, None).is_err());
    assert!(sales_service::checkout(&mut conn, CheckoutRequest {
        waiter_id: ann.id.clone(), user_id: None, payment_method: PaymentMethod::Cash,
        lines: vec![CartLine { item_id: "missing-item".into(), quantity: 1 }], note: None,
    }).is_err());
    assert_eq!(outbox(&conn).len(), before_noise, "noise must not reach the outbox");

    // ── The totals ──
    let rows = outbox(&conn);
    let mut per_table: BTreeMap<&str, usize> = BTreeMap::new();
    for r in &rows {
        *per_table.entry(r.table_name.as_str()).or_default() += 1;
    }
    let expected: BTreeMap<&str, usize> = BTreeMap::from([
        ("categories", 1),
        ("expenses", 2),
        ("items", 5),
        ("raw_material_closing_audit", 1),
        ("raw_material_month_closing_lines", 4),
        ("raw_material_month_closings", 3),
        ("raw_material_purchases", 2),
        ("raw_materials", 2),
        ("sale_items", 4),
        ("sales", 6),
        ("settings", 2),
        ("users", 1),
        ("waiters", 3),
    ]);
    assert_eq!(per_table, expected);
    assert_eq!(rows.len(), 36);

    // Every payload is a full snapshot of its own row and keeps local-only columns out.
    for r in &rows {
        let json: Value = serde_json::from_str(r.payload.as_deref().expect("payload")).unwrap();
        let obj = json.as_object().expect("payload is an object");
        assert!(!obj.contains_key("legacy_id"), "{} carries legacy_id", r.table_name);
        assert!(obj.contains_key("updated_at"), "{} lacks updated_at", r.table_name);
        let id_text = match &obj["id"] {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        assert_eq!(id_text, r.record_id, "{} payload id differs from record_id", r.table_name);
        match r.table_name.as_str() {
            "users" => assert!(!obj.contains_key("failed_login_attempts") && !obj.contains_key("locked_until")),
            "settings" => {
                for k in ["sync_enabled", "sync_host", "sync_port", "sync_dbname", "sync_user", "sync_cursor", "device_id", "backup_enabled"] {
                    assert!(!obj.contains_key(k), "settings payload carries {k}");
                }
            }
            _ => {}
        }
    }

    // A sale line is never queued before its sale.
    for (pos, r) in rows.iter().enumerate() {
        if r.table_name == "sale_items" {
            let json: Value = serde_json::from_str(r.payload.as_deref().unwrap()).unwrap();
            let sale_id = json["sale_id"].as_str().unwrap();
            assert!(
                rows[..pos].iter().any(|p| p.table_name == "sales" && p.record_id == sale_id),
                "sale_items entry {} precedes its sale",
                r.record_id
            );
        }
    }
    let _ = sale1;
}
