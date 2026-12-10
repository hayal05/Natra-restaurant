//! P5-06: weeks offline. Three weeks of trading with no connection, thousands of outbox rows,
//! then a link that comes back only in short bursts, then a healthy one.
//!
//! P3-39 proved the idea with about 1,300 rows and one clean reconnect. This file adds what a
//! real long outage looks like:
//!   - the backlog is built DAY BY DAY, with failed sync attempts in between (the 30-second loop
//!     keeps trying); the failed attempts must cost nothing: nothing parked, no attempt charged,
//!     nothing lost, and the backlog only ever grows by what was written;
//!   - the link comes back but dies again part-way (three times): every batch that got through
//!     stays done, the rest stays waiting and uncharged, nothing is sent twice, order is kept;
//!   - one healthy cycle then sends the rest in batches: none over the entry or size limit, each
//!     entry exactly once, oldest first, every sale line after its sale, and then it is quiet.
//!
//! No server is needed: a fake cloud answers like the real one and can be switched off and on.
//! It is not a timing test; the elapsed time of the final cycle is only printed
//! (`cargo test --lib sync::weeks_offline_tests -- --nocapture`).

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Instant;

use crate::database::Db;
use crate::errors::{AppError, AppResult};
use crate::models::item::ItemType;
use crate::services::inventory_service::{self, NewItem};
use crate::services::{auth_service, financial_service, waiter_service};

use super::cycle::run_cycle;
use super::offline_backlog_tests::queue_counts;
use super::outbox::{DEFAULT_BATCH_BYTES, DEFAULT_BATCH_ENTRIES};
use super::queue;
use super::transport::{
    EntryResult, EntryStatus, PullPage, PushBatch, PushEntry, PushResponse, SyncTransport,
};
use super::two_device_tests::{count, new_device, outbox_left, sell};

const DAYS: usize = 21;
const SALES_PER_DAY: usize = 70; // each: 1 sale + 2 lines = 3 outbox entries
const EXPENSES_PER_DAY: usize = 3;
/// The background loop tries again and again; two failed tries a day is plenty to prove the point.
const FAILED_TRIES_PER_DAY: usize = 2;
/// Marks "no limit" in `FlakyCloud::pushes_left`.
const UNLIMITED: usize = usize::MAX;

/// A cloud that accepts everything, but only while the link is up and only for as many pushes as
/// it was allowed (after that the "network" drops again, like a bad mobile connection).
struct FlakyCloud {
    online: AtomicBool,
    pushes_left: AtomicUsize,
    /// Every pushed batch, in the order received.
    batches: Mutex<Vec<Vec<PushEntry>>>,
}

impl FlakyCloud {
    fn new() -> Self {
        FlakyCloud { online: AtomicBool::new(false), pushes_left: AtomicUsize::new(UNLIMITED), batches: Mutex::new(vec![]) }
    }
    /// The link comes up and survives `pushes` pushes (`UNLIMITED` = stays up).
    fn link_up(&self, pushes: usize) {
        self.pushes_left.store(pushes, Ordering::SeqCst);
        self.online.store(true, Ordering::SeqCst);
    }
    fn offline_error() -> AppError {
        AppError::Sync("could not connect to cloud.example:5432 (the network is down)".into())
    }
    fn received(&self) -> Vec<Vec<PushEntry>> {
        self.batches.lock().unwrap().clone()
    }
}

impl SyncTransport for FlakyCloud {
    async fn push(&self, batch: &PushBatch) -> AppResult<PushResponse> {
        if !self.online.load(Ordering::SeqCst) {
            return Err(FlakyCloud::offline_error());
        }
        // Take one push from the allowance; none left = the link just dropped.
        let allowed = self
            .pushes_left
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| match n {
                0 => None,
                UNLIMITED => Some(UNLIMITED),
                n => Some(n - 1),
            })
            .is_ok();
        if !allowed {
            return Err(FlakyCloud::offline_error());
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
            return Err(FlakyCloud::offline_error());
        }
        Ok(PullPage { next_cursor: since, has_more: false, latest_seq: since, count: 0, changes: vec![] })
    }

    async fn schema_version(&self) -> AppResult<i32> {
        if !self.online.load(Ordering::SeqCst) {
            return Err(FlakyCloud::offline_error());
        }
        Ok(crate::sync::connection_test::REQUIRED_SCHEMA_VERSION)
    }
}

struct Shop {
    db: Db,
    admin: String,
    waiter: String,
    cola: String,
    burger: String,
}

fn open_shop() -> Shop {
    let db = new_device();
    let (admin, waiter, cola, burger) = {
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
    Shop { db, admin, waiter, cola, burger }
}

/// One day of trading: `SALES_PER_DAY` two-line sales and `EXPENSES_PER_DAY` expenses.
fn work_one_day(shop: &Shop, day: usize) {
    for i in 0..SALES_PER_DAY {
        let qty = ((day + i) % 4) as i64 + 1;
        sell(
            &shop.db,
            shop.waiter.as_str(),
            shop.admin.as_str(),
            &[(shop.cola.as_str(), qty), (shop.burger.as_str(), 1)],
        );
    }
    let conn = shop.db.lock();
    for i in 0..EXPENSES_PER_DAY {
        financial_service::create_expense(&conn, "Supplies", None, 1_000 + (day * 10 + i) as i64, None, None).unwrap();
    }
}

/// Every entry still waiting has never been charged an attempt.
fn assert_nothing_charged(db: &Db, when: &str) {
    let conn = db.lock();
    let waiting = queue::pending(&conn, 100_000).unwrap();
    let charged = waiting.iter().filter(|e| e.attempts != 0).count();
    assert_eq!(charged, 0, "{when}: {charged} waiting entries were charged an attempt for a network problem");
}

#[tokio::test]
async fn three_weeks_offline_then_a_bad_link_then_a_good_one_loses_nothing_and_sends_nothing_twice() {
    let shop = open_shop();
    let cloud = FlakyCloud::new(); // the link is down

    // ---- Phase 1: three weeks of trading, the sync loop failing all the while.
    let mut previous = outbox_left(&shop.db);
    for day in 1..=DAYS {
        work_one_day(&shop, day);
        for attempt in 1..=FAILED_TRIES_PER_DAY {
            let report = run_cycle(&shop.db, &cloud).await;
            assert!(report.ran, "day {day}, try {attempt}");
            let error = report.error.as_deref().expect("an offline cycle must say so");
            assert!(error.contains("could not connect"), "day {day}: {error}");
            assert_eq!(report.pushed, 0, "day {day}");
            assert_eq!(report.stop_code, None, "day {day}: being offline must never stop the loop for good");
        }
        let now = outbox_left(&shop.db);
        assert!(
            now >= previous + SALES_PER_DAY * 3 + EXPENSES_PER_DAY,
            "day {day}: the backlog must grow by at least what was written ({previous} -> {now})"
        );
        previous = now;
    }
    let total = previous;
    assert_eq!(count(&shop.db, "sales"), (DAYS * SALES_PER_DAY) as i64);
    assert!(total >= DAYS * (SALES_PER_DAY * 3 + EXPENSES_PER_DAY), "expected thousands of rows, got {total}");
    assert!(total > 8 * DEFAULT_BATCH_ENTRIES, "the backlog must need many batches, got {total}");
    assert_eq!(queue_counts(&shop.db), (total as i64, 0, 0), "nothing synced or parked after three weeks offline");
    assert_nothing_charged(&shop.db, "after three weeks offline");
    assert!(cloud.received().is_empty());

    // ---- Phase 2: the link keeps coming back and dying part-way (3, then 2, then 1 batches).
    let mut sent_so_far = 0usize;
    for pushes in [3usize, 2, 1] {
        let before = cloud.received().len();
        cloud.link_up(pushes);
        let report = run_cycle(&shop.db, &cloud).await;

        let error = report.error.as_deref().expect("the link died during the cycle, the report must say so");
        assert!(error.contains("could not connect"), "{error}");
        assert_eq!(report.stop_code, None, "a dropped link is never a reason to stop for good");

        let got = cloud.received();
        assert_eq!(got.len() - before, pushes, "exactly the allowed number of batches got through");
        let sent_now: usize = got[before..].iter().map(Vec::len).sum();
        assert_eq!(report.pushed, sent_now, "the report must count what really arrived");
        sent_so_far += sent_now;

        assert_eq!(
            queue_counts(&shop.db),
            ((total - sent_so_far) as i64, sent_so_far as i64, 0),
            "batches that got through stay done; the rest stays waiting, nothing parked"
        );
        assert_nothing_charged(&shop.db, "after a link that died mid-cycle");
    }
    assert!(sent_so_far < total, "the test needs something left for the healthy cycle");

    // ---- Phase 3: the link is good. One cycle sends the rest.
    cloud.link_up(UNLIMITED);
    let started = Instant::now();
    let report = run_cycle(&shop.db, &cloud).await;
    eprintln!(
        "[P5-06] final cycle: {} entries in {:?} ({} batches in total)",
        report.pushed,
        started.elapsed(),
        cloud.received().len()
    );
    assert_eq!(report.error, None, "{:?}", report.error);
    assert_eq!(report.pushed, total - sent_so_far);
    assert_eq!(report.rejected, 0);
    assert_eq!(queue_counts(&shop.db), (0, total as i64, 0));

    // ---- What the cloud saw over the whole story.
    let batches = cloud.received();
    assert!(
        batches.len() >= total.div_ceil(DEFAULT_BATCH_ENTRIES),
        "{total} entries need at least {} batches, got {}",
        total.div_ceil(DEFAULT_BATCH_ENTRIES),
        batches.len()
    );
    for (n, b) in batches.iter().enumerate() {
        assert!(!b.is_empty() && b.len() <= DEFAULT_BATCH_ENTRIES, "batch {n} has {} entries", b.len());
        let payload_bytes: usize = b.iter().map(|e| e.payload.to_string().len()).sum();
        assert!(payload_bytes <= DEFAULT_BATCH_BYTES, "batch {n} is {payload_bytes} bytes of payload, over the limit");
    }
    let sent: Vec<&PushEntry> = batches.iter().flatten().collect();
    assert_eq!(sent.len(), total, "every entry exactly once, across the dropped links too");

    let ids: Vec<i64> = sent.iter().map(|e| e.queue_id.expect("queue id")).collect();
    assert!(ids.windows(2).all(|w| w[0] < w[1]), "oldest first, no entry twice, even across restarts of the push");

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
    assert_eq!(sales_seen.len(), DAYS * SALES_PER_DAY);

    // ---- Nothing left: the next cycle is quiet.
    let again = run_cycle(&shop.db, &cloud).await;
    assert_eq!(again.error, None);
    assert_eq!(again.pushed, 0);
    assert_eq!(cloud.received().len(), batches.len(), "a second cycle must not send anything");
    assert_eq!(queue_counts(&shop.db), (0, total as i64, 0));
}
