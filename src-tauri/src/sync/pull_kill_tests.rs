//! P5-07: the app is killed in the middle of a pull; the database holds no partial state.
//!
//! A pull has two moments, and the app can die in either:
//!   1. READING: `pull::fetch_since` asks the server for page after page and keeps them in memory.
//!      Nothing is written locally yet, so a kill here must change nothing at all.
//!   2. APPLYING: `commit::apply_and_advance` writes every change AND the cursor in ONE SQLite
//!      transaction (it also drops and re-creates triggers inside it). A kill before the commit
//!      must leave the old rows, the old cursor and ALL the triggers, because SQLite throws an
//!      uncommitted transaction away when the file is opened again.
//! After either kill the next cycle starts from the stored cursor and ends with every change
//! exactly once: no duplicates, nothing skipped, and nothing queued for upload (pulled rows are
//! not the outbox's business).
//!
//! "Killed" while reading is a cycle cancelled by a timeout while the fake server never answers a
//! chosen page (what the manager's cycle time limit, or closing the app, does). "Killed" while
//! applying is a transaction that is filled and then dropped without `commit()`, checked from a
//! second connection to the same file (a real file in WAL mode, like the app's own database).
//!
//! Run: `cargo test --lib sync::pull_kill_tests`

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use rusqlite::Connection;
use serde_json::json;

use crate::database::{migrations, Db};
use crate::errors::{AppError, AppResult};
use crate::services::settings_service;

use super::cycle::run_cycle;
use super::pull::{self, DEFAULT_PAGE_SIZE};
use super::transport::{PullChange, PullPage, PushBatch, PushResponse, SyncTransport};
use super::{apply, cursor};

/// 1,300 changes = three pages of at most 500 (500 + 500 + 300).
const TOTAL: usize = 1_300;

// ---------------------------------------------------------------- the fake server

#[derive(Clone, Copy, PartialEq, Eq)]
enum Plan {
    /// Answers every call.
    Healthy,
    /// The `n`-th pull call (1-based, counted from the last `set_plan`) never answers.
    HangOnPull(usize),
}

/// A server log of waiter changes (seq 1, 2, 3, ...) that pages like `pull_changes`.
struct Cloud {
    log: Mutex<Vec<PullChange>>,
    plan: Mutex<Plan>,
    pulls: Mutex<usize>,
    /// The `since` of every pull call, in order.
    since_seen: Mutex<Vec<i64>>,
}

fn waiter_change(seq: i64) -> PullChange {
    let id = format!("w-{seq:05}");
    PullChange {
        seq,
        table_name: "waiters".into(),
        record_id: id.clone(),
        op: "insert".into(),
        payload: json!({
            "id": id, "full_name": format!("Waiter {seq}"), "phone": null, "profile_photo": null,
            "is_active": 1, "created_at": "2026-12-01 08:00:00", "updated_at": "2026-12-08 09:00:00",
            "restaurant_id": "r-1", "device_id": "other", "deleted_at": null
        }),
        device_id: Some("other".into()),
        created_at: None,
    }
}

impl Cloud {
    fn with_waiters(n: usize) -> Self {
        let cloud = Cloud {
            log: Mutex::new(Vec::new()),
            plan: Mutex::new(Plan::Healthy),
            pulls: Mutex::new(0),
            since_seen: Mutex::new(Vec::new()),
        };
        cloud.grow_to(n);
        cloud
    }

    /// Add changes until the log holds `n` of them.
    fn grow_to(&self, n: usize) {
        let mut log = self.log.lock().unwrap();
        while log.len() < n {
            let seq = log.len() as i64 + 1;
            log.push(waiter_change(seq));
        }
    }

    fn set_plan(&self, plan: Plan) {
        *self.plan.lock().unwrap() = plan;
        *self.pulls.lock().unwrap() = 0;
    }

    fn last_since(&self) -> Option<i64> {
        self.since_seen.lock().unwrap().last().copied()
    }
}

impl SyncTransport for Cloud {
    async fn push(&self, _batch: &PushBatch) -> AppResult<PushResponse> {
        // These tests only pull: the outbox is empty, so a push call is a bug.
        Err(AppError::Sync("unexpected push in a pull-only test".into()))
    }

    async fn pull(&self, since: i64, limit: u32, _include_own: bool) -> AppResult<PullPage> {
        let n = {
            let mut pulls = self.pulls.lock().unwrap();
            *pulls += 1;
            *pulls
        };
        self.since_seen.lock().unwrap().push(since);
        let plan = *self.plan.lock().unwrap();
        if plan == Plan::HangOnPull(n) {
            std::future::pending::<()>().await; // the answer never arrives
        }

        let log = self.log.lock().unwrap();
        let rest: Vec<&PullChange> = log.iter().filter(|c| c.seq > since).collect();
        let page: Vec<PullChange> = rest.iter().take(limit as usize).map(|c| (*c).clone()).collect();
        let next_cursor = page.last().map(|c| c.seq).unwrap_or(since);
        let latest_seq = log.last().map(|c| c.seq).unwrap_or(since);
        Ok(PullPage {
            next_cursor,
            has_more: rest.len() > page.len(),
            latest_seq,
            count: page.len() as i64,
            changes: page,
        })
    }

    async fn schema_version(&self) -> AppResult<i32> {
        Ok(crate::sync::connection_test::REQUIRED_SCHEMA_VERSION)
    }
}

// ---------------------------------------------------------------- the local database

fn scratch_dir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("natra-pull-kill-{}", crate::ids::new_id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Open (or reopen = "restart the app") the database file the way `Db::init` does.
fn open_file_db(path: &Path) -> Db {
    let conn = Connection::open(path).unwrap();
    conn.execute_batch("PRAGMA foreign_keys = ON; PRAGMA journal_mode = WAL;").unwrap();
    migrations::run(&conn).unwrap();
    settings_service::ensure_device_id(&conn).unwrap();
    settings_service::ensure_restaurant_id(&conn).unwrap();
    Db(Mutex::new(conn))
}

/// Everything a half-finished pull could have left behind.
#[derive(Debug, PartialEq, Eq)]
struct Snapshot {
    waiters: i64,
    cursor: i64,
    outbox: i64,
    /// Every trigger by name: applying drops some and puts them back inside its transaction.
    triggers: Vec<String>,
}

fn snapshot(conn: &Connection) -> Snapshot {
    let count = |sql: &str| -> i64 { conn.query_row(sql, [], |r| r.get(0)).unwrap() };
    let mut stmt = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'trigger' ORDER BY name")
        .unwrap();
    let names: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    Snapshot {
        waiters: count("SELECT COUNT(*) FROM waiters"),
        cursor: cursor::read(conn).unwrap(),
        outbox: count("SELECT COUNT(*) FROM sync_queue"),
        triggers: names,
    }
}

fn snap(db: &Db) -> Snapshot {
    let conn = db.lock();
    snapshot(&conn)
}

/// Run a cycle that is cancelled after a short time: the "kill".
async fn killed_cycle(db: &Db, cloud: &Cloud) {
    let outcome = tokio::time::timeout(Duration::from_millis(300), run_cycle(db, cloud)).await;
    assert!(outcome.is_err(), "the cycle was supposed to hang on a pull page and be cancelled");
}

// ---------------------------------------------------------------- killed while reading

#[tokio::test]
async fn killed_while_reading_pages_changes_nothing_and_the_restart_pulls_everything_once() {
    let dir = scratch_dir();
    let path = dir.join("natra.db");
    let cloud = Cloud::with_waiters(TOTAL);
    assert!(TOTAL > 2 * DEFAULT_PAGE_SIZE as usize, "the pull must need three pages");

    let before = {
        let db = open_file_db(&path);
        snap(&db)
    };
    assert_eq!((before.waiters, before.cursor, before.outbox), (0, 0, 0));

    // Killed on page 1, 2, 3 (the last), then 3 and 2 again; each time the database is exactly as
    // it was, and each time the app is closed and opened again before the next try.
    for page in [1usize, 2, 3, 3, 2] {
        let db = open_file_db(&path);
        cloud.set_plan(Plan::HangOnPull(page));
        killed_cycle(&db, &cloud).await;
        assert_eq!(snap(&db), before, "killed while reading page {page}: nothing may have changed");
        drop(db);
        assert_eq!(snap(&open_file_db(&path)), before, "and the same after a restart");
    }

    // A working connection: everything arrives once, from cursor 0.
    let db = open_file_db(&path);
    cloud.set_plan(Plan::Healthy);
    let report = run_cycle(&db, &cloud).await;
    assert_eq!(report.error, None, "{:?}", report.error);
    assert_eq!(report.pulled, TOTAL);
    let after = snap(&db);
    assert_eq!(after.waiters, TOTAL as i64, "every change exactly once");
    assert_eq!(after.cursor, TOTAL as i64);
    assert_eq!(after.outbox, 0, "pulled rows are never queued for upload");
    assert_eq!(after.triggers, before.triggers, "no trigger lost or added");
    assert_eq!(cloud.last_since(), Some(1_000), "pages were asked for after 0, 500 and 1000");

    // And it stays quiet afterwards: the next pull starts after the final change and finds nothing.
    let again = run_cycle(&db, &cloud).await;
    assert_eq!(again.error, None, "{:?}", again.error);
    assert_eq!(again.pulled, 0);
    assert_eq!(cloud.last_since(), Some(TOTAL as i64), "the saved cursor is the last change");
    assert_eq!(snap(&db), after);

    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn killed_during_a_later_pull_keeps_what_the_earlier_pull_saved_and_resumes_from_it() {
    let dir = scratch_dir();
    let path = dir.join("natra.db");
    let cloud = Cloud::with_waiters(700);

    // Pull 1 finishes: 700 changes, cursor 700.
    let db = open_file_db(&path);
    let report = run_cycle(&db, &cloud).await;
    assert_eq!(report.error, None, "{:?}", report.error);
    assert_eq!((snap(&db).waiters, snap(&db).cursor), (700, 700));
    let saved = snap(&db);

    // The server gets 600 more; pull 2 is killed on its second page.
    cloud.grow_to(TOTAL);
    cloud.set_plan(Plan::HangOnPull(2));
    killed_cycle(&db, &cloud).await;
    assert_eq!(snap(&db), saved, "the killed pull neither lost nor half-added anything");
    drop(db);

    // Restart: the cycle resumes from the saved cursor, not from 0, and finishes the job.
    let db = open_file_db(&path);
    assert_eq!(snap(&db), saved);
    cloud.set_plan(Plan::Healthy);
    let report = run_cycle(&db, &cloud).await;
    assert_eq!(report.error, None, "{:?}", report.error);
    assert_eq!(report.pulled, TOTAL - 700, "only the missing 600");
    let seen = cloud.since_seen.lock().unwrap().clone();
    assert_eq!(seen.first(), Some(&0), "the very first pull started from nothing");
    assert!(seen.contains(&700), "the restart resumed from the saved cursor 700: {seen:?}");
    assert_eq!(seen.last(), Some(&1_200), "its second page started after change 1200: {seen:?}");
    let after = snap(&db);
    assert_eq!((after.waiters, after.cursor, after.outbox), (TOTAL as i64, TOTAL as i64, 0));

    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------- killed while applying

#[tokio::test]
async fn killed_before_the_commit_leaves_the_old_rows_the_old_cursor_and_every_trigger() {
    let dir = scratch_dir();
    let path = dir.join("natra.db");
    let cloud = Cloud::with_waiters(TOTAL);

    // The whole set is fetched (memory only), as the cycle does.
    let fetched = pull::fetch_since(&cloud, 0, DEFAULT_PAGE_SIZE, true).await.unwrap();
    assert_eq!(fetched.changes.len(), TOTAL);
    assert_eq!(fetched.pages, 3);

    let db = open_file_db(&path);
    let before = snap(&db);
    {
        let mut conn = db.lock();
        let tx = conn.transaction().unwrap();
        let summary = apply::apply_changes(&tx, &fetched.changes).unwrap();
        assert_eq!(summary.inserted, TOTAL, "everything was written inside the transaction");
        cursor::advance(&tx, fetched.next_cursor).unwrap();

        // The app dies HERE: all rows written, the cursor moved, the commit never happens.
        // Anyone else reading the file (the next start of the app, a backup) sees the old state.
        let other = Connection::open(&path).unwrap();
        assert_eq!(snapshot(&other), before, "an uncommitted pull is invisible to other connections");

        // Dropping a transaction rolls it back: what SQLite does with it after a crash.
        drop(tx);
        assert_eq!(snapshot(&conn), before, "after the rollback the old state is back, triggers included");
    }

    // Restart: reopen the file; the state is still the old one.
    drop(db);
    let db = open_file_db(&path);
    assert_eq!(snap(&db), before);

    // And the next cycle completes the job from the old cursor.
    cloud.set_plan(Plan::Healthy);
    let report = run_cycle(&db, &cloud).await;
    assert_eq!(report.error, None, "{:?}", report.error);
    assert_eq!(report.pulled, TOTAL);
    let after = snap(&db);
    assert_eq!((after.waiters, after.cursor, after.outbox), (TOTAL as i64, TOTAL as i64, 0));
    assert_eq!(after.triggers, before.triggers);

    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_change_that_cannot_be_applied_on_the_last_page_leaves_nothing_from_the_earlier_pages() {
    // 1,299 good changes and, as the very last one, a change for a table that does not exist: the
    // apply fails after 1,299 rows were written inside the transaction.
    let cloud = Cloud::with_waiters(TOTAL - 1);
    {
        let mut log = cloud.log.lock().unwrap();
        let bad = PullChange { table_name: "no_such_table".into(), ..waiter_change(TOTAL as i64) };
        log.push(bad);
    }

    let dir = scratch_dir();
    let path = dir.join("natra.db");
    let db = open_file_db(&path);
    let before = snap(&db);

    let report = run_cycle(&db, &cloud).await;
    assert!(report.error.is_some(), "the bad change must be reported");
    assert_eq!(report.pulled, 0, "nothing counts as pulled");
    assert_eq!(snap(&db), before, "no row, no cursor move, no lost trigger");

    // The same failure after a restart changes nothing either.
    drop(db);
    let db = open_file_db(&path);
    assert_eq!(snap(&db), before);

    // Once the server no longer sends the bad change, the next cycle takes everything cleanly.
    let fixed = Cloud::with_waiters(TOTAL - 1);
    let report = run_cycle(&db, &fixed).await;
    assert_eq!(report.error, None, "{:?}", report.error);
    assert_eq!(report.pulled, TOTAL - 1);
    let after = snap(&db);
    assert_eq!((after.waiters, after.cursor, after.outbox), ((TOTAL - 1) as i64, (TOTAL - 1) as i64, 0));
    assert_eq!(after.triggers, before.triggers);

    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}
