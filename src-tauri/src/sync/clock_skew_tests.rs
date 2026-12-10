//! P3-42: a device whose clock is 2 hours ahead must not change what sync delivers or in which
//! order. The plan (docs/OFFLINE_SYNC_PLAN.md, section 7) says device clocks are not trusted:
//!   - the ORDER of changes is the server's `seq`, never a timestamp;
//!   - append-only rows (sales, sale lines, expenses...) are all delivered, whatever their times;
//!   - a settlement or reversal is never lost because of which clock is ahead.
//! The one place a clock does count is last-write-wins on master data (an item price): there the
//! later `updated_at` wins, so a clock that is ahead can win a conflict it should have lost. That is
//! a known limit, not tested as a goal (see PROGRESS.md, P3-42).
//!
//! The skew is injected, not waited for: `skew_sale` moves a sale's `created_at` (the time the
//! reports and the month guard use) forward in the local row AND in its still-pending outbox
//! entry, exactly as if the device had stamped it with a fast clock. `updated_at` is NOT moved:
//! `trg_sales_updated_at` (migration 002) sets it to the real "now" after every UPDATE of a sale,
//! so a skewed `updated_at` cannot be written through SQL on this table; the outbox payload is
//! filled from the row as the trigger left it, so row and payload always agree.
//!
//! The live test needs the scratch PostgreSQL of P3-38 (`#[ignore]`d, same command, module
//! `sync::clock_skew_tests`). The other tests need no server.

use serde_json::{Map, Value};

use crate::database::schema::sync_status;
use crate::database::Db;
use crate::models::item::ItemType;
use crate::services::inventory_service::{self, NewItem};
use crate::services::{auth_service, waiter_service};

use super::policy::{decide, Decision};
use super::two_device_tests::{count, dump, ids_of, new_device, outbox_left, sell, sync};
use super::join;
use super::transport::SyncTransport;

const SKEW_HOURS: i64 = 2;

/// Make the sale look as if it was created by a clock `hours` ahead (`created_at` only, see above).
fn skew_sale(db: &Db, sale_id: &str, hours: i64) {
    let conn = db.lock();
    let shift = format!("+{hours} hours");
    let changed = conn
        .execute(
            "UPDATE sales SET created_at = datetime(created_at, ?1) WHERE id = ?2",
            rusqlite::params![shift, sale_id],
        )
        .unwrap();
    assert_eq!(changed, 1, "sale {sale_id} not found");
    let (created, updated): (String, String) = conn
        .query_row("SELECT created_at, updated_at FROM sales WHERE id = ?1", [sale_id], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    let queued = conn
        .execute(
            "UPDATE sync_queue SET payload = json_set(payload, '$.created_at', ?1, '$.updated_at', ?2)
             WHERE table_name = 'sales' AND record_id = ?3 AND status = ?4",
            rusqlite::params![created, updated, sale_id, sync_status::PENDING],
        )
        .unwrap();
    assert_eq!(queued, 1, "the sale has no pending outbox entry to skew");
}

fn created_at(db: &Db, sale_id: &str) -> String {
    let conn = db.lock();
    conn.query_row("SELECT created_at FROM sales WHERE id = ?1", [sale_id], |r| r.get(0)).unwrap()
}

/// admin + waiter + one item on `db`; returns (admin id, waiter id, item id).
fn open_restaurant(db: &Db) -> (String, String, String) {
    let mut conn = db.lock();
    let admin = auth_service::initialize_admin(&mut conn, "owner", "correct horse", "The Owner").unwrap();
    let waiter = waiter_service::create_waiter(&conn, "Ann", None, None).unwrap();
    let cola = inventory_service::create_item(&conn, NewItem {
        category_id: None, name: "Cola".into(), item_type: ItemType::ReadyMade,
        purchase_cost: Some(50), selling_price: 200,
    }).unwrap();
    (admin.id, waiter.id, cola.id)
}

// ---------------------------------------------------------------- no server needed

#[test]
fn skewing_a_sale_moves_the_row_and_its_pending_payload_together() {
    let db = new_device();
    let (admin, waiter, cola) = open_restaurant(&db);
    let sale = sell(&db, &waiter, &admin, &[(&cola, 1)]);
    let before = created_at(&db, &sale);

    skew_sale(&db, &sale, SKEW_HOURS);

    let after = created_at(&db, &sale);
    assert!(after > before, "{after} should be later than {before}");
    let conn = db.lock();
    let expected: String = conn
        .query_row("SELECT datetime(?1, ?2)", rusqlite::params![before, format!("+{SKEW_HOURS} hours")], |r| r.get(0))
        .unwrap();
    assert_eq!(after, expected);
    let payload: String = conn
        .query_row(
            "SELECT payload FROM sync_queue WHERE table_name = 'sales' AND record_id = ?1",
            [&sale],
            |r| r.get(0),
        )
        .unwrap();
    let json: Value = serde_json::from_str(&payload).unwrap();
    assert_eq!(json["created_at"], after.as_str());
    let local_updated: String =
        conn.query_row("SELECT updated_at FROM sales WHERE id = ?1", [&sale], |r| r.get(0)).unwrap();
    assert_eq!(json["updated_at"], local_updated.as_str());
}

fn row(v: Value) -> Map<String, Value> {
    v.as_object().unwrap().clone()
}

/// A settled sale stays settled whichever of the two clocks is ahead.
#[test]
fn a_settlement_survives_whichever_clock_is_ahead() {
    let behind = "2026-12-05 08:00:00";
    let ahead = "2026-12-05 10:00:00";
    let settle = ["is_settled", "settled_at"];
    let open = |at: &str| row(serde_json::json!({ "is_settled": 0, "settled_at": null, "updated_at": at }));
    let settled = |at: &str| row(serde_json::json!({ "is_settled": 1, "settled_at": at, "updated_at": at }));

    // The settling device's clock is behind, the other copy looks newer: the settlement is kept.
    assert_eq!(
        decide("sales", &settled(behind), &open(ahead)),
        Decision::Apply { keep_local: settle.to_vec() }
    );
    // The settling device's clock is ahead: the open copy is older and changes nothing.
    assert_eq!(decide("sales", &settled(ahead), &open(behind)), Decision::Skip);
    // This device has the open copy; the settled one arrives, newer or older by the clocks.
    assert_eq!(decide("sales", &open(behind), &settled(ahead)), Decision::Apply { keep_local: vec![] });
    assert_eq!(
        decide("sales", &open(ahead), &settled(behind)),
        Decision::ApplyOnly { columns: settle.to_vec() }
    );
}

/// Rows that are only ever added are never skipped for having a "wrong" time: a copy this device
/// does not have yet is inserted, and an identical replay is left alone.
#[test]
fn append_only_rows_do_not_depend_on_their_times() {
    let ahead = "2026-12-05 10:00:00";
    let same = row(serde_json::json!({ "id": "x", "updated_at": ahead }));
    // Same row seen twice (replay), with a fast clock: nothing to do.
    assert_eq!(decide("sale_items", &same, &same), Decision::Skip);
    assert_eq!(decide("expenses", &same, &same), Decision::Skip);
}

// ---------------------------------------------------------------- live (scratch PostgreSQL)

#[tokio::test]
#[ignore = "needs a scratch PostgreSQL with TLS and postgres/001..025 applied, see two_device_tests.rs"]
async fn a_device_two_hours_ahead_changes_neither_the_data_nor_the_order() {
    // ---- Setup: A opens the restaurant, B joins.
    let a = new_device();
    let (admin, waiter, cola) = open_restaurant(&a);
    sync(&a, "A (setup)").await;
    let b = new_device();
    {
        let conn = b.lock();
        join::begin_join(&conn, &ids_of(&a).0).unwrap();
    }
    sync(&b, "B (join)").await;

    // ---- Real-time order: S1 (A), S2 (B, clock 2 h ahead), S3 (A). Each is synced when it is made,
    //      so the server receives them in exactly that order.
    let s1 = sell(&a, &waiter, &admin, &[(&cola, 1)]);
    sync(&a, "A (S1)").await;
    let s2 = sell(&b, &waiter, &admin, &[(&cola, 2)]);
    skew_sale(&b, &s2, SKEW_HOURS);
    sync(&b, "B (S2, fast clock)").await;
    let s3 = sell(&a, &waiter, &admin, &[(&cola, 3)]);
    sync(&a, "A (S3)").await;
    sync(&b, "B (catch up)").await;
    sync(&a, "A (catch up)").await;

    // The skew is really there: by their times S2 looks newer than S3, though it was made earlier.
    let (t1, t2, t3) = (created_at(&a, &s1), created_at(&a, &s2), created_at(&a, &s3));
    assert!(t2 > t3, "S2 ({t2}) should look newer than S3 ({t3})");
    assert!(t1 < t3);

    // ---- Nothing lost, nothing changed: both devices hold the same 3 sales, S2 with its fast time.
    assert_eq!(count(&a, "sales"), 3);
    assert_eq!(count(&b, "sales"), 3);
    assert_eq!(created_at(&b, &s2), t2, "the skewed time must arrive unchanged");
    assert_eq!(dump(&a.lock(), "sales"), dump(&b.lock(), "sales"));
    assert_eq!(dump(&a.lock(), "sale_items"), dump(&b.lock(), "sale_items"));
    assert_eq!(outbox_left(&a), 0);
    assert_eq!(outbox_left(&b), 0);

    // ---- The server's order is the order of arrival, not the order of the times.
    let transport = super::two_device_tests::connect(&a).await.unwrap();
    let page = transport.pull(0, 1000, true).await.unwrap();
    assert!(!page.has_more);
    let seqs: Vec<i64> = page.changes.iter().map(|c| c.seq).collect();
    assert!(seqs.windows(2).all(|w| w[0] < w[1]), "the log must be in seq order");
    let order: Vec<&str> = page
        .changes
        .iter()
        .filter(|c| c.table_name == "sales")
        .map(|c| c.record_id.as_str())
        .collect();
    assert_eq!(order, vec![s1.as_str(), s2.as_str(), s3.as_str()], "the log follows arrival, not clocks");
}
