//! P3-41: the same item's price is edited on both devices while they are offline. The winner must
//! be decided by the edit times alone (last write wins on `updated_at`), the same on both devices
//! and whatever order they sync in; a tie is decided by arrival order at the server.
//!
//! The live test needs the scratch PostgreSQL of P3-38 (same `NATRA_TEST_PG_*` variables and
//! command, see the top of `two_device_tests.rs`) and is `#[ignore]`d. Edit times are fixed in the
//! year 2099 so they are always newer than the "now" stamped when the items were created, and the
//! device clocks never matter (they are not read).
//!
//!   round 1, sync order A, B, A, B
//!     item 1: A 250 at 10:00, B 300 at 10:05  -> B's edit is later  -> 300 on both
//!     item 2: A 400 at 10:10, B 350 at 10:05  -> A's edit is later  -> 400 on both
//!     item 3: A 500 and B 600 at the SAME time 10:20 -> equal prices on both, and 600: B reached
//!             the server second, and the later arrival wins a tie (postgres/013)
//!   round 2, the other sync order B, A, B, A
//!     item 4: A 700 at 11:00, B 800 at 11:05  -> 800 on both
//!     item 5: A 900 at 11:10, B 850 at 11:05  -> 900 on both
//!   so "later edit wins" holds whether the later edit is pushed first or second.

use rusqlite::params;

use crate::database::Db;
use crate::models::item::ItemType;
use crate::services::inventory_service::{self, NewItem};
use crate::services::auth_service;

use super::queue::Operation;
use super::record::record_change;
use super::two_device_tests::{dump, ids_of, new_device, sync};
use super::join;

/// Change an item's price with an explicit edit time, queueing the change like the real service.
fn set_price_at(db: &Db, item_id: &str, price: i64, at: &str) {
    let mut conn = db.lock();
    let tx = conn.transaction().unwrap();
    let changed = tx
        .execute(
            "UPDATE items SET selling_price = ?1, updated_at = ?2 WHERE id = ?3",
            params![price, at, item_id],
        )
        .unwrap();
    assert_eq!(changed, 1, "item {item_id} not found");
    record_change(&tx, "items", item_id, Operation::Update).unwrap();
    tx.commit().unwrap();
}

fn price(db: &Db, item_id: &str) -> i64 {
    let conn = db.lock();
    conn.query_row("SELECT selling_price FROM items WHERE id = ?1", [item_id], |r| r.get(0)).unwrap()
}

fn same_price_on_both(a: &Db, b: &Db, item_id: &str, expected: Option<i64>, what: &str) {
    let (pa, pb) = (price(a, item_id), price(b, item_id));
    assert_eq!(pa, pb, "{what}: the two devices disagree (A {pa}, B {pb})");
    if let Some(expected) = expected {
        assert_eq!(pa, expected, "{what}: wrong winner");
    }
}

#[test]
fn an_edit_with_an_explicit_time_keeps_that_time_in_the_row_and_in_the_outbox() {
    let db = new_device();
    let item_id = {
        let conn = db.lock();
        inventory_service::create_item(&conn, NewItem {
            category_id: None, name: "Cola".into(), item_type: ItemType::ReadyMade,
            purchase_cost: Some(50), selling_price: 200,
        }).unwrap().id
    };
    set_price_at(&db, &item_id, 250, "2099-01-01 10:00:00");

    let conn = db.lock();
    let stamped: String = conn
        .query_row("SELECT updated_at FROM items WHERE id = ?1", [&item_id], |r| r.get(0))
        .unwrap();
    assert_eq!(stamped, "2099-01-01 10:00:00", "the updated_at trigger must keep an explicit time");

    let last = crate::sync::queue::pending(&conn, 100).unwrap().into_iter().last().unwrap();
    assert_eq!(last.table_name, "items");
    let payload: serde_json::Value = serde_json::from_str(last.payload.as_deref().unwrap()).unwrap();
    assert_eq!(payload["updated_at"], "2099-01-01 10:00:00");
    assert_eq!(payload["selling_price"], 250);
}

#[tokio::test]
#[ignore = "needs a scratch PostgreSQL with TLS and postgres/001..025 applied, see two_device_tests.rs"]
async fn the_later_price_edit_wins_on_both_devices_in_any_sync_order() {
    // ---- Setup: A creates 5 items, B joins; both start from the same catalog.
    let a = new_device();
    let items: Vec<String> = {
        let mut conn = a.lock();
        auth_service::initialize_admin(&mut conn, "owner", "correct horse", "The Owner").unwrap();
        (1..=5)
            .map(|n| {
                inventory_service::create_item(&conn, NewItem {
                    category_id: None, name: format!("Item {n}"), item_type: ItemType::Cookable,
                    purchase_cost: None, selling_price: 100 * n,
                }).unwrap().id
            })
            .collect()
    };
    sync(&a, "A (setup)").await;

    let b = new_device();
    {
        let conn = b.lock();
        join::begin_join(&conn, &ids_of(&a).0).unwrap();
    }
    sync(&b, "B (join)").await;
    for id in &items {
        same_price_on_both(&a, &b, id, None, "after joining");
    }

    // ---- Round 1: edits on both devices (offline), sync order A, B, A, B.
    set_price_at(&a, &items[0], 250, "2099-01-01 10:00:00");
    set_price_at(&b, &items[0], 300, "2099-01-01 10:05:00");
    set_price_at(&a, &items[1], 400, "2099-01-01 10:10:00");
    set_price_at(&b, &items[1], 350, "2099-01-01 10:05:00");
    set_price_at(&a, &items[2], 500, "2099-01-01 10:20:00");
    set_price_at(&b, &items[2], 600, "2099-01-01 10:20:00");
    for (db, name) in [(&a, "A (round 1, pass 1)"), (&b, "B (round 1, pass 1)"), (&a, "A (round 1, pass 2)"), (&b, "B (round 1, pass 2)")] {
        sync(db, name).await;
    }
    same_price_on_both(&a, &b, &items[0], Some(300), "item 1: B edited later");
    same_price_on_both(&a, &b, &items[1], Some(400), "item 2: A edited later");
    same_price_on_both(&a, &b, &items[2], Some(600), "item 3: equal times, the later arrival (B) wins");

    // ---- Round 2: the other sync order, B, A, B, A.
    set_price_at(&a, &items[3], 700, "2099-01-01 11:00:00");
    set_price_at(&b, &items[3], 800, "2099-01-01 11:05:00");
    set_price_at(&a, &items[4], 900, "2099-01-01 11:10:00");
    set_price_at(&b, &items[4], 850, "2099-01-01 11:05:00");
    for (db, name) in [(&b, "B (round 2, pass 1)"), (&a, "A (round 2, pass 1)"), (&b, "B (round 2, pass 2)"), (&a, "A (round 2, pass 2)")] {
        sync(db, name).await;
    }
    same_price_on_both(&a, &b, &items[3], Some(800), "item 4: B edited later");
    same_price_on_both(&a, &b, &items[4], Some(900), "item 5: A edited later");

    // ---- The whole items table is identical, and nothing is left to send.
    let (ra, rb) = (dump(&a.lock(), "items"), dump(&b.lock(), "items"));
    assert_eq!(ra, rb, "the items tables differ");
    assert_eq!(super::two_device_tests::outbox_left(&a), 0);
    assert_eq!(super::two_device_tests::outbox_left(&b), 0);
}
