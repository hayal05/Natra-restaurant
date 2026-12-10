//! One sync cycle: push the outbox, THEN pull what the other devices did (P3-22).
//!
//! `run_cycle` only talks to the cloud through `SyncTransport`, so the tests drive it with a
//! fake server; `manager::run_once` hands it the real `BoundTransport`.
//!
//! FIRST, the database version (P3-25): `schema_version()` must be at least
//! `connection_test::REQUIRED_SCHEMA_VERSION`, otherwise the cycle ends BEFORE anything is sent or
//! applied, so an old database is never fed payloads it cannot store. The message names both
//! versions and says what to do; it has no refusal code, so the loop backs off (up to 5 min)
//! and recovers by itself once the database is upgraded. A newer database is fine (the database
//! is upgraded before the apps; there is no "app too old" marker on the server).
//!
//! PUSH, in batches (`outbox::next_batch`, at most 500 entries / 512 KB each):
//! 1. read the next batch (the database lock is released before the network call: a std
//!    `MutexGuard` is never held across an `.await`, the rest of the app keeps working while
//!    the call is on the wire);
//! 2. send it; map the answer (`PushOutcome::from_response`); write it back with
//!    `mark::record_push_result` (synced / rejected / skipped, one local transaction);
//! 3. read the next batch only when this one was FULLY accepted. A rejected, damaged or
//!    unanswered entry stays pending (attempts + 1 for the first two), so reading again right
//!    away would send it again and burn its attempts within one cycle; it waits for the next
//!    cycle instead, where the backoff (P3-14/P3-23) spaces the retries.
//! If the whole call fails (network, TLS, refused batch) or the answer cannot be trusted, the
//! reason is remembered on the entries (`mark::record_call_failure`, no attempt charged), the
//! pull is SKIPPED (the same connection just failed) and the cycle ends with that error.
//!
//! PULL, only after a push that did not fail as a whole: read every page after the stored
//! cursor (`pull::fetch_since`, `include_own = true` so the merged row of an entry this device
//! pushed comes back, finding P2-26), then apply and move the cursor in one transaction
//! (`commit::apply_and_advance`). A failed pull loses nothing: the cursor did not move, the next
//! cycle reads the same range again.
//!
//! The report keeps what was done before a failure (`pushed` stays even if the pull fails).

use crate::database::Db;
use crate::errors::{AppError, AppResult};

use super::connection_test::schema_problem;
use super::manager::SyncReport;
use super::outbox::{self, BatchLimits};
use super::push::PushOutcome;
use super::transport::SyncTransport;
use super::{commit, cursor, mark, pull};

/// Safety stop for the push loop (500 entries per batch = 500,000 entries). Reaching it just
/// ends the push part of this cycle; the rest goes in the next one.
const MAX_PUSH_BATCHES: usize = 1000;

/// Run one push-then-pull cycle against `transport`. Never returns an error: every problem is
/// in `SyncReport::error` (and `stop_code` when retrying cannot help).
pub async fn run_cycle<T: SyncTransport>(db: &Db, transport: &T) -> SyncReport {
    let mut report = SyncReport { ran: true, ..SyncReport::default() };

    if let Err(e) = check_schema(transport).await {
        report.fail(&e);
        return report;
    }
    if let Err(e) = push_all(db, transport, &mut report).await {
        report.fail(&e);
        return report;
    }
    if let Err(e) = pull_all(db, transport, &mut report).await {
        report.fail(&e);
    }
    report
}

/// Refuse to sync with a database that is too old for this app. A failing version call is
/// returned as it is (network trouble, handled like any other failed call).
pub(crate) async fn check_schema<T: SyncTransport>(transport: &T) -> AppResult<()> {
    let found = transport.schema_version().await?;
    match schema_problem(found) {
        Some(problem) => Err(AppError::Sync(problem)),
        None => Ok(()),
    }
}

/// Remember why a whole call failed, on the entries it carried. Best effort: failing to write
/// the note must not hide the original error.
fn note_call_failure(db: &Db, queue_ids: &[i64], error: &AppError) {
    let conn = db.lock();
    if let Err(e) = mark::record_call_failure(&conn, queue_ids, &error.to_string()) {
        eprintln!("[sync] could not record the push failure: {e}");
    }
}

async fn push_all<T: SyncTransport>(db: &Db, transport: &T, report: &mut SyncReport) -> AppResult<()> {
    for _ in 0..MAX_PUSH_BATCHES {
        let next = {
            let conn = db.lock();
            outbox::next_batch(&conn, BatchLimits::default())?
        };
        if next.is_empty() {
            return Ok(());
        }

        // Only damaged entries in the window: nothing to send, but they are charged so they get
        // parked and stop being read forever. Then stop; the entries behind them go next cycle.
        if next.batch.entries.is_empty() {
            let conn = db.lock();
            let summary = mark::record_push_result(&conn, &PushOutcome::default(), &next.skipped)?;
            report.rejected += summary.skipped;
            return Ok(());
        }

        let queue_ids: Vec<i64> = next.batch.entries.iter().filter_map(|e| e.queue_id).collect();

        let response = match transport.push(&next.batch).await {
            Ok(r) => r,
            Err(e) => {
                note_call_failure(db, &queue_ids, &e);
                return Err(e);
            }
        };
        let outcome = match PushOutcome::from_response(&next.batch, &response) {
            Ok(o) => o,
            Err(e) => {
                note_call_failure(db, &queue_ids, &e);
                return Err(e);
            }
        };

        let summary = {
            let conn = db.lock();
            mark::record_push_result(&conn, &outcome, &next.skipped)?
        };
        report.pushed += summary.synced;
        report.rejected += summary.rejected + summary.skipped;

        let fully_accepted = summary.rejected == 0 && summary.skipped == 0 && summary.unanswered == 0;
        if !(next.has_more && fully_accepted && summary.synced > 0) {
            return Ok(());
        }
    }
    Ok(())
}

async fn pull_all<T: SyncTransport>(db: &Db, transport: &T, report: &mut SyncReport) -> AppResult<()> {
    let since = {
        let conn = db.lock();
        cursor::read(&conn)?
    };
    let fetched = pull::fetch_since(transport, since, pull::DEFAULT_PAGE_SIZE, true).await?;
    {
        let mut conn = db.lock();
        commit::apply_and_advance(&mut conn, &fetched)?;
    }
    report.pulled = fetched.changes.len();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::migrations;
    use crate::services::settings_service;
    use crate::sync::queue::{self, Operation};
    use crate::sync::transport::{
        EntryResult, EntryStatus, PullChange, PullPage, PushBatch, PushResponse,
    };
    use rusqlite::Connection;
    use serde_json::json;
    use std::collections::VecDeque;
    use std::sync::Mutex;

    fn db() -> Db {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        migrations::run(&conn).unwrap();
        settings_service::ensure_device_id(&conn).unwrap();
        settings_service::ensure_restaurant_id(&conn).unwrap();
        Db(Mutex::new(conn))
    }

    fn add_entries(db: &Db, n: usize) {
        let conn = db.lock();
        for i in 0..n {
            let id = crate::ids::new_id();
            queue::enqueue(&conn, "waiters", &id, Operation::Insert, Some(&json!({ "id": id, "n": i }))).unwrap();
        }
    }

    fn waiter_change(seq: i64, id: &str, name: &str) -> PullChange {
        PullChange {
            seq,
            table_name: "waiters".into(),
            record_id: id.into(),
            op: "insert".into(),
            payload: json!({
                "id": id, "full_name": name, "phone": null, "profile_photo": null, "is_active": 1,
                "created_at": "2026-12-01 08:00:00", "updated_at": "2026-12-08 09:00:00",
                "restaurant_id": "r-1", "device_id": "other", "deleted_at": null
            }),
            device_id: Some("other".into()),
            created_at: None,
        }
    }

    fn page(changes: Vec<PullChange>, next_cursor: i64) -> PullPage {
        PullPage { next_cursor, has_more: false, latest_seq: next_cursor, count: changes.len() as i64, changes }
    }

    #[derive(Clone)]
    enum PushMode {
        AcceptAll,
        RejectAll(&'static str),
        Fail(&'static str),
        /// An answer for an entry that was not sent (cannot be trusted).
        BadAnswer,
    }

    struct Fake {
        calls: Mutex<Vec<String>>,
        mode: PushMode,
        pages: Mutex<VecDeque<Result<PullPage, &'static str>>>,
        /// What `schema_version()` answers; `Err` text = the call fails.
        version: Result<i32, &'static str>,
    }

    impl Fake {
        fn new(mode: PushMode) -> Self {
            Fake {
                calls: Mutex::new(vec![]),
                mode,
                pages: Mutex::new(VecDeque::new()),
                version: Ok(crate::sync::connection_test::REQUIRED_SCHEMA_VERSION),
            }
        }
        fn with_pages(self, pages: Vec<Result<PullPage, &'static str>>) -> Self {
            *self.pages.lock().unwrap() = pages.into();
            self
        }
        fn with_version(mut self, version: Result<i32, &'static str>) -> Self {
            self.version = version;
            self
        }
        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl SyncTransport for Fake {
        async fn push(&self, batch: &PushBatch) -> AppResult<PushResponse> {
            self.calls.lock().unwrap().push(format!("push:{}", batch.entries.len()));
            let status_for = |_: usize| match self.mode {
                PushMode::RejectAll(_) => EntryStatus::Error,
                _ => EntryStatus::Applied,
            };
            match &self.mode {
                PushMode::Fail(text) => Err(AppError::Sync((*text).to_string())),
                PushMode::BadAnswer => Ok(PushResponse {
                    count: 1,
                    errors: 0,
                    results: vec![EntryResult {
                        index: batch.entries.len() + 5,
                        queue_id: None,
                        table_name: None,
                        record_id: None,
                        status: EntryStatus::Applied,
                        code: None,
                        message: None,
                        seq: Some(1),
                    }],
                }),
                mode => {
                    let results: Vec<EntryResult> = batch
                        .entries
                        .iter()
                        .enumerate()
                        .map(|(i, e)| EntryResult {
                            index: i,
                            queue_id: e.queue_id,
                            table_name: Some(e.table_name.clone()),
                            record_id: Some(e.record_id.clone()),
                            status: status_for(i),
                            code: match mode {
                                PushMode::RejectAll(code) => Some((*code).to_string()),
                                _ => None,
                            },
                            message: match mode {
                                PushMode::RejectAll(_) => Some("refused by a rule".into()),
                                _ => None,
                            },
                            seq: Some(i as i64 + 1),
                        })
                        .collect();
                    let errors = results.iter().filter(|r| r.status == EntryStatus::Error).count() as i64;
                    Ok(PushResponse { count: results.len() as i64, errors, results })
                }
            }
        }

        async fn pull(&self, since: i64, _limit: u32, include_own: bool) -> AppResult<PullPage> {
            self.calls.lock().unwrap().push(format!("pull:{since}:{}", if include_own { "own" } else { "others" }));
            match self.pages.lock().unwrap().pop_front() {
                Some(Ok(p)) => Ok(p),
                Some(Err(text)) => Err(AppError::Sync(text.to_string())),
                None => Ok(page(vec![], since)),
            }
        }

        async fn schema_version(&self) -> AppResult<i32> {
            self.version.map_err(|text| AppError::Sync(text.to_string()))
        }
    }

    fn count(db: &Db, status: &str) -> i64 {
        let conn = db.lock();
        conn.query_row("SELECT COUNT(*) FROM sync_queue WHERE status = ?1", [status], |r| r.get(0)).unwrap()
    }

    fn waiters(db: &Db) -> i64 {
        let conn = db.lock();
        conn.query_row("SELECT COUNT(*) FROM waiters", [], |r| r.get(0)).unwrap()
    }

    fn cursor_now(db: &Db) -> i64 {
        let conn = db.lock();
        cursor::read(&conn).unwrap()
    }

    #[tokio::test]
    async fn pushes_first_then_pulls_and_applies() {
        let db = db();
        add_entries(&db, 3);
        let before = waiters(&db);
        let fake = Fake::new(PushMode::AcceptAll)
            .with_pages(vec![Ok(page(vec![waiter_change(5, "w-remote", "Abel")], 5))]);

        let report = run_cycle(&db, &fake).await;

        assert!(report.ran);
        assert_eq!(report.error, None);
        assert_eq!((report.pushed, report.pulled, report.rejected), (3, 1, 0));
        assert_eq!(fake.calls(), vec!["push:3".to_string(), "pull:0:own".to_string()], "push comes first");
        assert_eq!(count(&db, "synced"), 3);
        assert_eq!(count(&db, "pending"), 0);
        assert_eq!(waiters(&db), before + 1, "the pulled waiter was applied");
        assert_eq!(cursor_now(&db), 5);
    }

    #[tokio::test]
    async fn an_empty_outbox_makes_no_push_call_but_still_pulls() {
        let db = db();
        let fake = Fake::new(PushMode::AcceptAll);
        let report = run_cycle(&db, &fake).await;
        assert_eq!(report.error, None);
        assert_eq!((report.pushed, report.pulled), (0, 0));
        assert_eq!(fake.calls(), vec!["pull:0:own".to_string()]);
    }

    #[tokio::test]
    async fn pulling_starts_at_the_stored_cursor() {
        let db = db();
        {
            let conn = db.lock();
            cursor::advance(&conn, 7).unwrap();
        }
        let fake = Fake::new(PushMode::AcceptAll);
        run_cycle(&db, &fake).await;
        assert_eq!(fake.calls(), vec!["pull:7:own".to_string()]);
    }

    #[tokio::test]
    async fn a_long_outbox_goes_out_in_several_batches() {
        let db = db();
        add_entries(&db, 501);
        let fake = Fake::new(PushMode::AcceptAll);
        let report = run_cycle(&db, &fake).await;
        assert_eq!(report.pushed, 501);
        assert_eq!(
            fake.calls(),
            vec!["push:500".to_string(), "push:1".to_string(), "pull:0:own".to_string()]
        );
        assert_eq!(count(&db, "pending"), 0);
    }

    #[tokio::test]
    async fn a_rejection_stops_further_batches_but_the_pull_still_runs() {
        let db = db();
        add_entries(&db, 501);
        let fake = Fake::new(PushMode::RejectAll("invalid_value"));
        let report = run_cycle(&db, &fake).await;
        assert_eq!(report.pushed, 0);
        assert_eq!(report.rejected, 500, "only the first batch was sent");
        assert_eq!(report.error, None, "a rule rejection is not a failed cycle");
        assert_eq!(fake.calls(), vec!["push:500".to_string(), "pull:0:own".to_string()]);
        assert_eq!(count(&db, "synced"), 0);
    }

    #[tokio::test]
    async fn a_failed_push_call_skips_the_pull_and_keeps_the_entries() {
        let db = db();
        add_entries(&db, 2);
        let fake = Fake::new(PushMode::Fail("could not connect: connection refused"));
        let report = run_cycle(&db, &fake).await;

        assert!(report.error.as_deref().unwrap().contains("connection refused"));
        assert_eq!(report.stop_code, None, "a network failure is retried, never a stop");
        assert_eq!(report.pushed, 0);
        assert_eq!(fake.calls(), vec!["push:2".to_string()], "no pull after a failed push");
        assert_eq!(count(&db, "pending"), 2);
        let conn = db.lock();
        let (attempts, last_error): (i64, Option<String>) = conn
            .query_row("SELECT attempts, last_error FROM sync_queue ORDER BY id LIMIT 1", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        assert_eq!(attempts, 0, "a failed call charges no attempt");
        assert!(last_error.unwrap().contains("connection refused"), "the reason is remembered");
    }

    #[tokio::test]
    async fn a_permanent_refusal_sets_the_stop_code() {
        let db = db();
        add_entries(&db, 1);
        let fake = Fake::new(PushMode::Fail("device_belongs_to_other_restaurant: not yours"));
        let report = run_cycle(&db, &fake).await;
        assert_eq!(report.stop_code.as_deref(), Some("device_belongs_to_other_restaurant"));
        assert!(report.error.is_some());
        assert_eq!(count(&db, "pending"), 1);
    }

    #[tokio::test]
    async fn an_untrustworthy_answer_marks_nothing_and_ends_the_cycle() {
        let db = db();
        add_entries(&db, 2);
        let fake = Fake::new(PushMode::BadAnswer);
        let report = run_cycle(&db, &fake).await;
        assert!(report.error.is_some());
        assert_eq!(report.pushed, 0);
        assert_eq!(count(&db, "synced"), 0);
        assert_eq!(count(&db, "pending"), 2);
        assert_eq!(fake.calls(), vec!["push:2".to_string()]);
    }

    #[tokio::test]
    async fn a_failed_pull_keeps_what_was_pushed_and_the_old_cursor() {
        let db = db();
        add_entries(&db, 2);
        let fake = Fake::new(PushMode::AcceptAll).with_pages(vec![Err("server went away")]);
        let report = run_cycle(&db, &fake).await;
        assert_eq!(report.pushed, 2, "the push part is kept in the report");
        assert_eq!(report.pulled, 0);
        assert!(report.error.as_deref().unwrap().contains("server went away"));
        assert_eq!(count(&db, "synced"), 2);
        assert_eq!(cursor_now(&db), 0);
    }

    #[tokio::test]
    async fn a_change_that_cannot_be_applied_keeps_the_cursor_and_the_data() {
        let db = db();
        let before = waiters(&db);
        {
            let conn = db.lock();
            cursor::advance(&conn, 10).unwrap();
        }
        let bad = PullChange { table_name: "no_such_table".into(), ..waiter_change(12, "x", "X") };
        let fake = Fake::new(PushMode::AcceptAll)
            .with_pages(vec![Ok(page(vec![waiter_change(11, "w1", "Abel"), bad], 12))]);
        let report = run_cycle(&db, &fake).await;
        assert!(report.error.is_some());
        assert_eq!(report.pulled, 0);
        assert_eq!(cursor_now(&db), 10);
        assert_eq!(waiters(&db), before, "the good change was rolled back with the bad one");
    }

    #[tokio::test]
    async fn pulled_changes_are_not_queued_for_pushing_back() {
        let db = db();
        let fake = Fake::new(PushMode::AcceptAll)
            .with_pages(vec![Ok(page(vec![waiter_change(5, "w-remote", "Abel")], 5))]);
        run_cycle(&db, &fake).await;
        assert_eq!(count(&db, "pending"), 0, "applying remote changes queues nothing");
        // A second cycle therefore has nothing to push.
        let again = Fake::new(PushMode::AcceptAll);
        let report = run_cycle(&db, &again).await;
        assert_eq!(report.pushed, 0);
        assert_eq!(again.calls(), vec!["pull:5:own".to_string()]);
    }

    #[tokio::test]
    async fn an_old_database_is_refused_before_anything_is_sent_or_applied() {
        use crate::sync::connection_test::REQUIRED_SCHEMA_VERSION as REQUIRED;
        let db = db();
        add_entries(&db, 2);
        let before = waiters(&db);
        let fake = Fake::new(PushMode::AcceptAll)
            .with_version(Ok(REQUIRED - 1))
            .with_pages(vec![Ok(page(vec![waiter_change(5, "w", "Abel")], 5))]);
        let report = run_cycle(&db, &fake).await;

        let text = report.error.as_deref().unwrap();
        assert!(text.contains(&(REQUIRED - 1).to_string()) && text.contains(&REQUIRED.to_string()), "{text}");
        assert!(text.contains("administrator"), "says what to do: {text}");
        assert_eq!(report.stop_code, None, "recovers by itself once the database is upgraded");
        assert_eq!((report.pushed, report.pulled), (0, 0));
        assert!(fake.calls().is_empty(), "no push and no pull: {:?}", fake.calls());
        assert_eq!(count(&db, "pending"), 2, "the outbox is untouched");
        assert_eq!(waiters(&db), before);
        assert_eq!(cursor_now(&db), 0);
    }

    #[tokio::test]
    async fn a_database_without_the_setup_is_refused_too() {
        let db = db();
        let fake = Fake::new(PushMode::AcceptAll).with_version(Ok(0));
        let report = run_cycle(&db, &fake).await;
        assert!(report.error.as_deref().unwrap().contains("not installed"));
        assert!(fake.calls().is_empty());
    }

    #[tokio::test]
    async fn a_newer_database_is_fine() {
        use crate::sync::connection_test::REQUIRED_SCHEMA_VERSION as REQUIRED;
        let db = db();
        let fake = Fake::new(PushMode::AcceptAll).with_version(Ok(REQUIRED + 10));
        let report = run_cycle(&db, &fake).await;
        assert_eq!(report.error, None);
        assert_eq!(fake.calls(), vec!["pull:0:own".to_string()]);
    }

    #[tokio::test]
    async fn a_failing_version_call_ends_the_cycle_like_any_network_failure() {
        let db = db();
        add_entries(&db, 1);
        let fake = Fake::new(PushMode::AcceptAll).with_version(Err("connection reset"));
        let report = run_cycle(&db, &fake).await;
        assert!(report.error.as_deref().unwrap().contains("connection reset"));
        assert_eq!(report.stop_code, None);
        assert!(fake.calls().is_empty());
        assert_eq!(count(&db, "pending"), 1);
    }
}
