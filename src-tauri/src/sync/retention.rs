//! Daily cloud housekeeping (P5-10c): ask the server to compact the change log.
//!
//! The server side is `postgres/026_change_log_retention.sql` (`compact_change_log`): it removes
//! log rows that a newer row for the same record has replaced, that are older than 30 days and
//! that every recently seen device has pulled. It is safe for any device to ask, and asking twice
//! removes nothing more, so the rules here are simple:
//!
//! - It runs only AFTER a clean sync cycle (no error, no stop), from `manager::run_once_inner`,
//!   so the server knows how far this device has pulled and the connection is known to work.
//! - At most once per 24 hours per app run; after a failure again after 1 hour. The "when" lives
//!   in memory only: a restart may ask once more, which is harmless (idempotent) and cheaper
//!   than a migration for a timestamp.
//! - Up to `MAX_CALLS_PER_RUN` calls of `MAX_ROWS_PER_CALL` rows (a first run on a big log may
//!   need several); what is left waits for tomorrow.
//! - It can NEVER fail a sync cycle: the report of the cycle is not touched, an error is only
//!   written to the log. Total time is capped (`RUN_TIMEOUT`) because the one-cycle flag is held.

use std::sync::Mutex;
use std::time::Duration;

use super::transport::SyncTransport;

/// Rows older than this (and superseded and already pulled) are removed.
pub const KEEP_DAYS: i32 = 30;
/// Per call; the server accepts 1..=100000.
pub const MAX_ROWS_PER_CALL: i32 = 20_000;
pub const MAX_CALLS_PER_RUN: u32 = 5;
pub const RUN_EVERY_SECS: i64 = 24 * 60 * 60;
pub const RETRY_AFTER_FAILURE_SECS: i64 = 60 * 60;
/// Longest the whole run may take (each call also has its own 60 s limit in `bound.rs`).
pub const RUN_TIMEOUT: Duration = Duration::from_secs(120);

/// When the next run is due. Pure: the clock is passed in.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct RetentionState {
    next_due: Option<i64>,
}

impl RetentionState {
    pub fn is_due(&self, now_unix: i64) -> bool {
        self.next_due.map_or(true, |t| now_unix >= t)
    }

    pub fn after_run(&mut self, now_unix: i64, succeeded: bool) {
        let wait = if succeeded { RUN_EVERY_SECS } else { RETRY_AFTER_FAILURE_SECS };
        self.next_due = Some(now_unix.saturating_add(wait));
    }
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct RetentionReport {
    pub calls: u32,
    pub deleted: i64,
    /// Log rows of this restaurant left after the last call (None if no call succeeded).
    pub rows_left: Option<i64>,
    /// The call limit was reached while the server still had more to remove (continues next run).
    pub more_to_do: bool,
    pub error: Option<String>,
}

/// Call `compact_change_log` until the server says there is no more, at most
/// `MAX_CALLS_PER_RUN` times. Never returns an `Err`: a failure ends the loop and is reported.
pub async fn compact<T: SyncTransport>(transport: &T) -> RetentionReport {
    let mut report = RetentionReport::default();
    for _ in 0..MAX_CALLS_PER_RUN {
        match transport.compact_change_log(KEEP_DAYS, MAX_ROWS_PER_CALL).await {
            Ok(result) => {
                report.calls += 1;
                report.deleted = report.deleted.saturating_add(result.deleted);
                report.rows_left = Some(result.rows_left);
                report.more_to_do = result.has_more;
                if !result.has_more {
                    break;
                }
            }
            Err(e) => {
                report.error = Some(e.to_string());
                report.more_to_do = false;
                break;
            }
        }
    }
    report
}

/// The scheduling around `compact`, with the state and the clock passed in (testable).
/// `None` = not due, nothing was asked.
pub async fn run_if_due<T: SyncTransport>(
    transport: &T,
    state: &Mutex<RetentionState>,
    now_unix: i64,
) -> Option<RetentionReport> {
    {
        let guard = state.lock().unwrap_or_else(|e| e.into_inner());
        if !guard.is_due(now_unix) {
            return None;
        }
    }
    let report = match tokio::time::timeout(RUN_TIMEOUT, compact(transport)).await {
        Ok(report) => report,
        Err(_) => RetentionReport {
            error: Some(format!("tidying the change log took longer than {} s", RUN_TIMEOUT.as_secs())),
            ..RetentionReport::default()
        },
    };
    state
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .after_run(now_unix, report.error.is_none());
    Some(report)
}

static STATE: Mutex<RetentionState> = Mutex::new(RetentionState { next_due: None });

/// Called by the manager after a clean cycle. Writes one log line when something happened.
pub async fn after_good_cycle<T: SyncTransport>(transport: &T) -> Option<RetentionReport> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let report = run_if_due(transport, &STATE, now).await?;
    if let Some(line) = log_line(&report) {
        eprintln!("{line}");
    }
    Some(report)
}

/// The log text for a run (None when it did nothing worth saying).
pub fn log_line(report: &RetentionReport) -> Option<String> {
    if let Some(e) = &report.error {
        return Some(format!("[sync] change-log housekeeping failed (tries again in an hour): {e}"));
    }
    if report.deleted > 0 {
        let left = report.rows_left.map(|n| format!(", {n} left")).unwrap_or_default();
        let more = if report.more_to_do { "; more follows tomorrow" } else { "" };
        return Some(format!("[sync] change-log housekeeping removed {} old rows{left}{more}", report.deleted));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::errors::{AppError, AppResult};
    use crate::sync::transport::{CompactResult, PullPage, PushBatch, PushResponse};
    use std::sync::Mutex as StdMutex;

    /// A server that answers `compact_change_log` from a script and records what it was asked.
    struct Fake {
        script: StdMutex<Vec<AppResult<CompactResult>>>,
        asked: StdMutex<Vec<(i32, i32)>>,
    }

    fn answer(deleted: i64, has_more: bool, left: i64) -> AppResult<CompactResult> {
        Ok(CompactResult { cutoff_seq: 100, deleted, has_more, rows_left: left })
    }

    impl Fake {
        fn new(script: Vec<AppResult<CompactResult>>) -> Fake {
            Fake { script: StdMutex::new(script), asked: StdMutex::new(vec![]) }
        }
        fn calls(&self) -> usize {
            self.asked.lock().unwrap().len()
        }
    }

    impl SyncTransport for Fake {
        async fn push(&self, _b: &PushBatch) -> AppResult<PushResponse> {
            Err(AppError::Internal("unused".into()))
        }
        async fn pull(&self, _s: i64, _l: u32, _o: bool) -> AppResult<PullPage> {
            Err(AppError::Internal("unused".into()))
        }
        async fn schema_version(&self) -> AppResult<i32> {
            Err(AppError::Internal("unused".into()))
        }
        async fn compact_change_log(&self, keep_days: i32, max_rows: i32) -> AppResult<CompactResult> {
            self.asked.lock().unwrap().push((keep_days, max_rows));
            let mut s = self.script.lock().unwrap();
            if s.is_empty() { answer(0, false, 0) } else { s.remove(0) }
        }
    }

    /// A transport that does not override the method (what every other fake in the project is).
    struct Plain;
    impl SyncTransport for Plain {
        async fn push(&self, _b: &PushBatch) -> AppResult<PushResponse> { Err(AppError::Internal("unused".into())) }
        async fn pull(&self, _s: i64, _l: u32, _o: bool) -> AppResult<PullPage> { Err(AppError::Internal("unused".into())) }
        async fn schema_version(&self) -> AppResult<i32> { Err(AppError::Internal("unused".into())) }
    }

    #[test]
    fn the_schedule_is_daily_after_success_and_hourly_after_failure() {
        let mut s = RetentionState::default();
        assert!(s.is_due(0), "never run: due");
        s.after_run(1_000, true);
        assert!(!s.is_due(1_000 + RUN_EVERY_SECS - 1));
        assert!(s.is_due(1_000 + RUN_EVERY_SECS));
        s.after_run(5_000, false);
        assert!(!s.is_due(5_000 + RETRY_AFTER_FAILURE_SECS - 1));
        assert!(s.is_due(5_000 + RETRY_AFTER_FAILURE_SECS));
        s.after_run(i64::MAX, true); // absurd clock: no overflow panic
        assert!(!s.is_due(0));
    }

    #[tokio::test]
    async fn it_asks_with_the_documented_limits_and_stops_when_the_server_has_no_more() {
        let t = Fake::new(vec![answer(20_000, true, 90_000), answer(20_000, true, 70_000), answer(5, false, 69_995)]);
        let r = compact(&t).await;
        assert_eq!((r.calls, r.deleted, r.rows_left, r.more_to_do), (3, 40_005, Some(69_995), false));
        assert_eq!(r.error, None);
        assert!(t.asked.lock().unwrap().iter().all(|a| *a == (KEEP_DAYS, MAX_ROWS_PER_CALL)));
        assert_eq!((KEEP_DAYS, MAX_ROWS_PER_CALL), (30, 20_000));
    }

    #[tokio::test]
    async fn a_huge_backlog_is_cut_at_the_call_limit_and_continues_next_time() {
        let t = Fake::new((0..20).map(|_| answer(20_000, true, 1_000_000)).collect());
        let r = compact(&t).await;
        assert_eq!(r.calls, MAX_CALLS_PER_RUN);
        assert_eq!(t.calls(), MAX_CALLS_PER_RUN as usize);
        assert!(r.more_to_do);
        assert_eq!(r.error, None, "hitting the limit is not a failure");
        assert!(log_line(&r).unwrap().contains("more follows tomorrow"));
    }

    #[tokio::test]
    async fn a_failure_ends_the_run_keeps_what_was_done_and_is_reported_not_raised() {
        let t = Fake::new(vec![answer(100, true, 500), Err(AppError::Sync("could not connect to h:1: refused".into()))]);
        let r = compact(&t).await;
        assert_eq!((r.calls, r.deleted), (1, 100));
        assert!(r.error.as_deref().unwrap().contains("could not connect"));
        assert!(!r.more_to_do);
        assert!(log_line(&r).unwrap().contains("tries again in an hour"));
    }

    #[tokio::test]
    async fn a_transport_without_the_feature_gives_a_plain_report_error() {
        let r = compact(&Plain).await;
        assert_eq!(r.calls, 0);
        assert!(r.error.as_deref().unwrap().contains("cannot compact"), "{:?}", r.error);
    }

    #[tokio::test]
    async fn run_if_due_asks_once_a_day_and_retries_a_failure_after_an_hour() {
        let state = Mutex::new(RetentionState::default());
        let t = Fake::new(vec![answer(7, false, 3)]);
        let first = run_if_due(&t, &state, 10_000).await.expect("due on the first call");
        assert_eq!(first.deleted, 7);
        assert_eq!(t.calls(), 1);

        assert!(run_if_due(&t, &state, 10_000 + 3_600).await.is_none(), "not due within the day");
        assert_eq!(t.calls(), 1, "nothing was asked");
        assert!(run_if_due(&t, &state, 10_000 + RUN_EVERY_SECS).await.is_some(), "due after a day");
        assert_eq!(t.calls(), 2);

        // A failure: due again after an hour, not before.
        let failing = Fake::new(vec![Err(AppError::Sync("timed out".into()))]);
        let state2 = Mutex::new(RetentionState::default());
        let r = run_if_due(&failing, &state2, 50_000).await.unwrap();
        assert!(r.error.is_some());
        assert!(run_if_due(&failing, &state2, 50_000 + RETRY_AFTER_FAILURE_SECS - 1).await.is_none());
        assert!(run_if_due(&failing, &state2, 50_000 + RETRY_AFTER_FAILURE_SECS).await.is_some());
    }

    #[test]
    fn log_lines_only_when_something_happened() {
        assert_eq!(log_line(&RetentionReport { calls: 1, ..Default::default() }), None);
        let done = RetentionReport { calls: 1, deleted: 12, rows_left: Some(40), ..Default::default() };
        let line = log_line(&done).unwrap();
        assert!(line.contains("removed 12 old rows") && line.contains("40 left"), "{line}");
    }
}
