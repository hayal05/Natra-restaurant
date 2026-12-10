//! P1-73: every synced table has `updated_at`, and writes move it forward.
use crate::database::migrations;
use crate::services::{inventory_service, sales_service, settings_service, waiter_service};
use rusqlite::Connection;

const OLD: &str = "2000-01-01 00:00:00";

fn db() -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    migrations::run(&conn).unwrap();
    conn.execute_batch("PRAGMA foreign_keys = OFF;").unwrap();
    conn
}

fn stamp(conn: &Connection, table: &str) -> String {
    conn.query_row(&format!("SELECT updated_at FROM {table} LIMIT 1"), [], |r| r.get(0)).unwrap()
}

/// Only for tables without an `updated_at` trigger that would overwrite it.
fn age(conn: &Connection, table: &str) {
    conn.execute(&format!("UPDATE {table} SET updated_at = '{OLD}'"), []).unwrap();
}

#[test]
fn every_synced_table_has_updated_at() {
    let conn = db();
    for table in [
        "waiters", "categories", "items", "raw_materials", "raw_material_purchases",
        "raw_material_month_closings", "raw_material_month_closing_lines",
        "raw_material_closing_audit", "expenses", "sales", "sale_items", "users", "settings",
    ] {
        conn.prepare(&format!("SELECT updated_at FROM {table}"))
            .unwrap_or_else(|e| panic!("{table}: {e}"));
    }
}

#[test]
fn waiter_item_and_settings_writes_move_updated_at() {
    let conn = db();
    let waiter = waiter_service::create_waiter(&conn, "Alex", None, None).unwrap();
    age(&conn, "waiters");
    waiter_service::set_waiter_active(&conn, &waiter.id, false).unwrap();
    assert_ne!(stamp(&conn, "waiters"), OLD);

    conn.execute_batch("INSERT INTO items(id,name,type,selling_price) VALUES('i','Tea','cookable',10);").unwrap();
    age(&conn, "items");
    inventory_service::set_item_active(&conn, "i", false).unwrap();
    assert_ne!(stamp(&conn, "items"), OLD);
    age(&conn, "items");
    inventory_service::update_item_pricing(&conn, "i", 20, None).unwrap();
    assert_ne!(stamp(&conn, "items"), OLD);

    age(&conn, "settings");
    settings_service::update_general(&conn, "Natra", "ETB").unwrap();
    assert_ne!(stamp(&conn, "settings"), OLD);
    age(&conn, "settings");
    settings_service::set_backup_enabled(&conn, true).unwrap();
    assert_ne!(stamp(&conn, "settings"), OLD);
}

#[test]
fn settling_and_reversing_move_a_sales_updated_at() {
    for reverse in [false, true] {
        let conn = db();
        conn.execute(
            "INSERT INTO sales(id,waiter_id,total_amount,updated_at) VALUES('s','w',100,?1)",
            [OLD],
        ).unwrap();
        if reverse {
            sales_service::reverse_sale(&conn, "s").unwrap();
        } else {
            assert_eq!(waiter_service::settle_waiter(&conn, "w").unwrap(), 1);
        }
        assert_ne!(stamp(&conn, "sales"), OLD);
    }
}

#[test]
fn new_triggers_fill_bump_and_respect_updated_at() {
    let conn = db();
    conn.execute_batch(
        "INSERT INTO sale_items(id,sale_id,item_id,item_name,item_type,quantity,unit_price,line_total)
             VALUES('l','s','i','Tea','cookable',1,10,10);",
    ).unwrap();
    assert!(!stamp(&conn, "sale_items").is_empty());
    age(&conn, "sale_items");
    assert_eq!(stamp(&conn, "sale_items"), OLD);
    conn.execute("UPDATE sale_items SET quantity = 2", []).unwrap();
    assert_ne!(stamp(&conn, "sale_items"), OLD);
}
