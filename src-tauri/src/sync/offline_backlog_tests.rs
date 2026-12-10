//! P3-39: a device that stays offline for a long time and piles up many operations, then syncs.
//!
//! No server is needed: a fake cloud answers like the real one (accepts everything, remembers what
//! it was sent) and can be switched offline. What must hold:
//!   - while offline, nothing is lost, nothing is charged (no attempts, nothing parked), and the
//!     sync report says "could not reach" instead of pretending;
//!   - once online, ONE cycle sends the whole backlog in several batches, none over the batch
//!     limit, oldest first, every sale line after its sale, each entry exactly once;
//!   - a second cycle has nothing left to send.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use crate::database::Db;
use crate::errors::{AppError, AppResult};
use crate::models::item::ItemType;
use crate::services::inventory_service::{self, NewItem};
use crate::services::{auth_service, financial_service, waiter_service};

use super::cycle::run_cycle;
use super::outbox::DEFAULT_BATCH_ENTRIES;
use super::queue;
use super::transport::{
    EntryResult, EntryStatus, PullPage, PushBatch, PushEntry, PushResponse, SyncTransport,
};
use super::two_device_tests::{count, new_device, outbox_left, sell};

/// A cloud that accepts everything and can be unplugged.
struct Cloud {
    online: AtomicBool,
    /// Every pushed batch, in the order received.
    batches: Mutex<Vec<Vec<PushEntry>>>,
}

impl Cloud {
    fn new(online: bool) -> Self {
        Cloud { online: AtomicBool::new(online), batches: Mutex::new(vec![]) }
    }
    fn set_online(&self, online: bool) {
        self.online.store(online, Ordering::SeqCst);
    }
    fn offline_error() -> AppError {
        AppError::Sync("could not connect to cloud.example:5432 (the network is down)".into())
    }
    fn received(&self) -> Vec<Vec<PushEntry>> {
        self.batches.lock().unwrap().clone()
    }
}

impl SyncTransport for Cloud {
    async fn push(&self, batch: &PushBatch) -> AppResult<PushResponse> {
        if !self.online.load(Ordering::SeqCst) {
            return Err(Cloud::offline_error());
        }
        self.batches.lock().unwrap().push(batch.entries.clone());
        let results: Vec<EntryResult> = batch
            .entries
            .iter()
            .enumerate()
            .map(|(i, e)| EntryResult {
                index: i,
                queue_id: e.queue_id,
                table_name: Some(e.table_name.clone()),
                record_id: Some(e.record_id.clone()),
                status: EntryStatus::Applied,
                code: None,
                message: None,
                seq: Some(i as i64 + 1),
            })
            .collect();
        Ok(PushResponse { count: results.len() as i64, errors: 0, results })
    }

    async fn pull(&self, since: i64, _limit: u32, _include_own: bool) -> AppResult<PullPage> {
        if !self.online.load(Ordering::SeqCst) {
            return Err(Cloud::offline_error());
        }
        Ok(PullPage { next_cursor: since, has_more: false, latest_seq: since, count: 0, changes: vec![] })
    }

    async fn schema_version(&self) -> AppResult<i32> {
        if !self.online.load(Ordering::SeqCst) {
            return Err(Cloud::offline_error());
        }
        Ok(crate::sync::connection_test::REQUIRED_SCHEMA_VERSION)
    }
}

const SALES: usize = 400; // each: 1 sale + 2 lines = 3 outbox entries -> 1200
const EXPENSES: usize = 100;

/// A device that did a lot of work with no connection: setup, 400 two-line sales, 100 expenses.
pub(super) fn busy_offline_device() -> Db {
    let db = new_device();
    let (admin_id, waiter_id, cola_id, burger_id) = {
        let mut conn = db.lock();
        let admin = auth_service::initialize_admin(&mut conn, "owner", "correct horse", "The Owner").unwrap();
        let waiter = waiter_service::create_waiter(&conn, "Ann", None, None).unwrap();
        let cola = inventory_service::create_item(&conn, NewItem {
            category_id: None, name: "Cola".into(), item_type: ItemType::ReadyMade,
            purchase_cost: Some(50), selling_price: 200,
        }).unwrap();
        let burger = inventory_service::create_item(&conn, NewItem {
            category_id: None, name: "Burger".into(), item_type: ItemType::Cookable,
            purchase_cost: None, selling_price: 800,
        }).unwrap();
        (admin.id, waiter.id, cola.id, burger.id)
    };
    for i in 0..SALES {
        let qty = (i % 4) as i64 + 1;
        sell(&db, &waiter_id, &admin_id, &[(&cola_id, qty), (&burger_id, 1)]);
    }
    {
        let conn = db.lock();
        for i in 0..EXPENSES {
            financial_service::create_expense(&conn, "Supplies", None, 1_000 + i as i64, None, None).unwrap();
        }
    }
    db
}

pub(super) fn queue_counts(db: &Db) -> (i64, i64, i64) {
    let conn = db.lock();
    let c = queue::counts(&conn).unwrap();
    (c.pending, c.synced, c.failed)
}

#[tokio::test]
async fn a_long_offline_stretch_loses_nothing_and_is_sent_in_one_cycle() {
    let db = busy_offline_device();
    assert_eq!(count(&db, "sales"), SALES as i64);
    let total = outbox_left(&db);
    assert!(total >= SALES * 3 + EXPENSES, "expected a big backlog, got {total}");
    assert!(total > 2 * DEFAULT_BATCH_ENTRIES, "the backlog must need several batches, got {total}");

    // ---- Offline: two attempts fail, and cost nothing.
    let cloud = Cloud::new(false);
    for attempt in 1..=2 {
        let report = run_cycle(&db, &cloud).await;
        assert!(report.ran, "attempt {attempt}");
        let error = report.error.as_deref().expect("an offline cycle must report an error");
        assert!(error.contains("could not connect"), "{error}");
        assert_eq!(report.pushed, 0);
        assert_eq!(report.stop_code, None, "being offline must never stop the loop for good");
    }
    assert_eq!(queue_counts(&db), (total as i64, 0, 0), "nothing may be synced or parked while offline");
    {
        let conn = db.lock();
        let all = queue::pending(&conn, 100_000).unwrap();
        assert_eq!(all.len(), total);
        assert!(all.iter().all(|e| e.attempts == 0), "being offline must not charge attempts");
    }
    assert!(cloud.received().is_empty());

    // ---- Back online: ONE cycle sends everything.
    cloud.set_online(true);
    let report = run_cycle(&db, &cloud).await;
    assert_eq!(report.error, None, "{:?}", report.error);
    assert_eq!(report.pushed, total);
    assert_eq!(report.rejected, 0);
    assert_eq!(queue_counts(&db), (0, total as i64, 0));

    // ---- What the cloud saw.
    let batches = cloud.received();
    assert!(batches.len() >= 3, "a backlog of {total} needs at least 3 batches, got {}", batches.len());
    assert!(batches.iter().all(|b| !b.is_empty() && b.len() <= DEFAULT_BATCH_ENTRIES), "a batch is over the limit");
    let sent: Vec<&PushEntry> = batches.iter().flatten().collect();
    assert_eq!(sent.len(), total, "every entry exactly once");

    // Oldest first, no entry twice.
    let ids: Vec<i64> = sent.iter().map(|e| e.queue_id.expect("queue id")).collect();
    assert!(ids.windows(2).all(|w| w[0] < w[1]), "entries must arrive oldest first, without repeats");

    // A sale line never arrives before its sale.
    let mut sales_seen = BTreeSet::new();
    for e in &sent {
        match e.table_name.as_str() {
            "sales" => {
                sales_seen.insert(e.record_id.clone());
            }
            "sale_items" => {
                let sale_id = e.payload["sale_id"].as_str().expect("sale_id");
                assert!(sales_seen.contains(sale_id), "sale line {} arrived before its sale", e.record_id);
            }
            _ => {}
        }
    }
    assert_eq!(sales_seen.len(), SALES);

    // ---- Nothing left: the next cycle is quiet.
    let again = run_cycle(&db, &cloud).await;
    assert_eq!(again.error, None);
    assert_eq!(again.pushed, 0);
    assert_eq!(cloud.received().len(), batches.len(), "a second cycle must not send anything");
}

#[tokio::test]
async fn work_done_after_a_failed_attempt_joins_the_same_backlog() {
    let db = busy_offline_device();
    let cloud = Cloud::new(false);
    let first = run_cycle(&db, &cloud).await;
    assert!(first.error.is_some());
    let before = outbox_left(&db);

    // More work while still offline.
    {
        let conn = db.lock();
        for _ in 0..10 {
            financial_service::create_expense(&conn, "Gas", None, 500, None, None).unwrap();
        }
    }
    assert_eq!(outbox_left(&db), before + 10);

    cloud.set_online(true);
    let report = run_cycle(&db, &cloud).await;
    assert_eq!(report.error, None);
    assert_eq!(report.pushed, before + 10);
    assert_eq!(outbox_left(&db), 0);
}
