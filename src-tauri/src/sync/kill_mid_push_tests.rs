//! P3-40: the sync is killed in the middle of a push, the app starts again, and nothing is
//! duplicated or lost.
//!
//! "Killed" is a cycle that never finishes: the fake cloud stops answering on one chosen batch and
//! the cycle is cancelled with a timeout, exactly what the manager's cycle time limit does (and
//! what closing the app does). Local writes are single transactions, so the outbox is whole when
//! the cycle is dropped. Two moments matter:
//!   - AFTER the server applied the batch but before the client could mark it synced (the answer
//!     is lost): on restart the batch is sent again and the server must answer `already_applied`;
//!   - BEFORE the server applied it: on restart it is sent for the first time.
//! Either way the cloud ends with every entry exactly once and the outbox ends empty.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::Duration;

use crate::database::Db;
use crate::errors::AppResult;

use super::cycle::run_cycle;
use super::offline_backlog_tests::{busy_offline_device, queue_counts};
use super::outbox::DEFAULT_BATCH_ENTRIES;
use super::transport::{
    EntryResult, EntryStatus, PullPage, PushBatch, SyncTransport,
};
use super::two_device_tests::outbox_left;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Plan {
    /// Answers every call.
    Healthy,
    /// On push number `n` (1-based): store the batch, then never answer.
    HangAfterApplying(usize),
    /// On push number `n`: never answer and store nothing.
    HangBeforeApplying(usize),
}

/// A cloud that, like the real one, treats a replayed entry (same queue id) as already applied.
struct Cloud {
    plan: Mutex<Plan>,
    /// queue_id -> table, for every entry the server holds.
    stored: Mutex<BTreeMap<i64, String>>,
    pushes: Mutex<usize>,
    replays: Mutex<usize>,
}

impl Cloud {
    fn new(plan: Plan) -> Self {
        Cloud {
            plan: Mutex::new(plan),
            stored: Mutex::new(BTreeMap::new()),
            pushes: Mutex::new(0),
            replays: Mutex::new(0),
        }
    }
    fn set_plan(&self, plan: Plan) {
        *self.plan.lock().unwrap() = plan;
        *self.pushes.lock().unwrap() = 0;
    }
    fn stored_count(&self) -> usize {
        self.stored.lock().unwrap().len()
    }
    fn replays(&self) -> usize {
        *self.replays.lock().unwrap()
    }

    /// Apply the batch like the server: new entries are `Applied`, known ones `Ignored`.
    fn apply(&self, batch: &PushBatch) -> Vec<EntryResult> {
        let mut stored = self.stored.lock().unwrap();
        let mut replays = self.replays.lock().unwrap();
        batch
            .entries
            .iter()
            .enumerate()
            .map(|(i, e)| {
                let id = e.queue_id.expect("queue id");
                let known = stored.insert(id, e.table_name.clone()).is_some();
                if known {
                    *replays += 1;
                }
                EntryResult {
                    index: i,
                    queue_id: e.queue_id,
                    table_name: Some(e.table_name.clone()),
                    record_id: Some(e.record_id.clone()),
                    status: if known { EntryStatus::Ignored } else { EntryStatus::Applied },
                    code: if known { Some("already_applied".into()) } else { None },
                    message: None,
                    seq: Some(id),
                }
            })
            .collect()
    }
}

impl SyncTransport for Cloud {
    async fn push(&self, batch: &PushBatch) -> AppResult<super::transport::PushResponse> {
        let n = {
            let mut pushes = self.pushes.lock().unwrap();
            *pushes += 1;
            *pushes
        };
        let plan = *self.plan.lock().unwrap();
        if plan == Plan::HangBeforeApplying(n) {
            std::future::pending::<()>().await;
        }
        let results = self.apply(batch);
        if plan == Plan::HangAfterApplying(n) {
            std::future::pending::<()>().await; // the answer never arrives
        }
        let errors = results.iter().filter(|r| r.status == EntryStatus::Error).count() as i64;
        Ok(super::transport::PushResponse { count: results.len() as i64, errors, results })
    }

    async fn pull(&self, since: i64, _limit: u32, _include_own: bool) -> AppResult<PullPage> {
        Ok(PullPage { next_cursor: since, has_more: false, latest_seq: since, count: 0, changes: vec![] })
    }

    async fn schema_version(&self) -> AppResult<i32> {
        Ok(crate::sync::connection_test::REQUIRED_SCHEMA_VERSION)
    }
}

/// Run a cycle that is cancelled after a short time: the "kill".
async fn killed_cycle(db: &Db, cloud: &Cloud) {
    let outcome = tokio::time::timeout(Duration::from_millis(300), run_cycle(db, cloud)).await;
    assert!(outcome.is_err(), "the cycle was supposed to hang and be cancelled");
}

#[tokio::test]
async fn killed_after_the_server_applied_a_batch_the_restart_sends_no_duplicates() {
    let db = busy_offline_device();
    let total = outbox_left(&db);
    assert!(total > 2 * DEFAULT_BATCH_ENTRIES);

    // Batch 1 is applied and marked; batch 2 is applied but its answer is lost; then the kill.
    let cloud = Cloud::new(Plan::HangAfterApplying(2));
    killed_cycle(&db, &cloud).await;
    assert_eq!(cloud.stored_count(), 2 * DEFAULT_BATCH_ENTRIES, "the server holds two batches");
    assert_eq!(
        queue_counts(&db),
        ((total - DEFAULT_BATCH_ENTRIES) as i64, DEFAULT_BATCH_ENTRIES as i64, 0),
        "only the batch whose answer arrived is marked synced"
    );

    // Restart: same database, a working connection.
    cloud.set_plan(Plan::Healthy);
    let report = run_cycle(&db, &cloud).await;
    assert_eq!(report.error, None, "{:?}", report.error);
    assert_eq!(report.rejected, 0, "a replay is not a refusal");
    assert_eq!(cloud.replays(), DEFAULT_BATCH_ENTRIES, "exactly the unanswered batch was sent twice");
    assert_eq!(cloud.stored_count(), total, "every entry exactly once on the server");
    assert_eq!(queue_counts(&db), (0, total as i64, 0), "outbox empty, nothing parked");

    // And it stays quiet afterwards.
    let again = run_cycle(&db, &cloud).await;
    assert_eq!(again.pushed, 0);
    assert_eq!(cloud.replays(), DEFAULT_BATCH_ENTRIES);
}

#[tokio::test]
async fn killed_before_the_server_applied_a_batch_the_restart_sends_it_once() {
    let db = busy_offline_device();
    let total = outbox_left(&db);

    let cloud = Cloud::new(Plan::HangBeforeApplying(2));
    killed_cycle(&db, &cloud).await;
    assert_eq!(cloud.stored_count(), DEFAULT_BATCH_ENTRIES, "only batch 1 reached the server");
    assert_eq!(outbox_left(&db), total - DEFAULT_BATCH_ENTRIES);

    cloud.set_plan(Plan::Healthy);
    let report = run_cycle(&db, &cloud).await;
    assert_eq!(report.error, None, "{:?}", report.error);
    assert_eq!(cloud.replays(), 0, "nothing was sent twice");
    assert_eq!(cloud.stored_count(), total);
    assert_eq!(queue_counts(&db), (0, total as i64, 0));
}

#[tokio::test]
async fn killed_over_and_over_still_ends_with_every_entry_once() {
    let db = busy_offline_device();
    let total = outbox_left(&db);
    let cloud = Cloud::new(Plan::HangAfterApplying(1));

    // Each attempt dies right after the server applied its first batch; only batches that were
    // answered before the kill move the outbox forward, and replays change nothing.
    for _ in 0..3 {
        killed_cycle(&db, &cloud).await;
        cloud.set_plan(Plan::HangAfterApplying(1));
    }
    assert_eq!(cloud.stored_count(), DEFAULT_BATCH_ENTRIES, "the same first batch, three times");
    assert_eq!(cloud.replays(), 2 * DEFAULT_BATCH_ENTRIES);
    assert_eq!(outbox_left(&db), total, "no answer ever arrived, so nothing is marked");

    cloud.set_plan(Plan::Healthy);
    let report = run_cycle(&db, &cloud).await;
    assert_eq!(report.error, None, "{:?}", report.error);
    assert_eq!(cloud.stored_count(), total);
    assert_eq!(queue_counts(&db), (0, total as i64, 0));
}
