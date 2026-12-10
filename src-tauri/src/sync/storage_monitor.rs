//! Cloud storage monitor (P5-11): warn before the hosted database runs out of room.
//!
//! The hosted PostgreSQL has a size limit (2 GB on the plan this project uses). When it is full,
//! pushing stops working, so the person must hear about it BEFORE that. The server side is
//! `postgres/027_storage_usage.sql` (`storage_usage()`): the size of the whole database and of
//! `change_log` in bytes, no business data. The app owns the limit and the thresholds, so a plan
//! change is a constant here, not a database change:
//!
//! - **Warning** from 70 % of the limit, **Critical** from 90 %.
//! - The limit is `DEFAULT_LIMIT_BYTES` (2 GiB). For a MANUAL TEST with a small limit, start the
//!   app with the environment variable `NATRA_STORAGE_LIMIT_BYTES` set to a number of bytes
//!   (a fresh database is about 8 MB, so `10000000` shows the warning at once). A missing,
//!   zero, negative or unreadable value means the default.
//!
//! It runs only AFTER a clean sync cycle (the connection is known to work), from
//! `manager::run_once_inner`, at most once an hour (also after a failure: a failing check is
//! not worth hammering the server). It can NEVER fail a sync cycle: the cycle's report is not
//! touched and an error is only written to the log. The latest answer is kept in memory
//! (`latest()`, shown through `sync_status`); a restart simply asks again at the next cycle.
//! A change of server (host, port or database name) drops the old answer and asks at once, so
//! the numbers on screen never belong to another database.
//!
//! The decision logic (`level_for`, `percent_of`, `assess`) is pure and tested; the scheduling is
//! tested with a fake transport and the clock passed in.

use std::sync::Mutex;

use serde::Serialize;

use super::transport::{StorageUsage, SyncTransport};

/// 2 GiB, the plan's database size.
pub const DEFAULT_LIMIT_BYTES: i64 = 2 * 1024 * 1024 * 1024;
/// At or above this share of the limit the person is warned.
pub const WARN_PERCENT: i64 = 70;
/// At or above this share the warning becomes urgent.
pub const CRITICAL_PERCENT: i64 = 90;
/// Environment variable that replaces the limit (manual testing with a small value).
pub const LIMIT_ENV: &str = "NATRA_STORAGE_LIMIT_BYTES";
/// Between two checks, after a success and after a failure alike.
pub const CHECK_EVERY_SECS: i64 = 60 * 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum StorageLevel {
    /// Below 70 %.
    Ok,
    /// 70 % up to (not including) 90 %.
    Warning,
    /// 90 % or more.
    Critical,
}

/// What the screens read. Whole numbers only; the wording is built in the frontend.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StorageStatus {
    pub level: StorageLevel,
    /// Size of the whole cloud database.
    pub used_bytes: i64,
    /// The limit it was compared with.
    pub limit_bytes: i64,
    /// `used / limit` in whole percent, rounded DOWN (so 69.9 % shows as 69 and is not a warning;
    /// can be above 100).
    pub percent: i64,
    /// The `change_log` part of `used_bytes` (what the daily compaction can shrink).
    pub change_log_bytes: i64,
    /// When the size was read (seconds since 1970).
    pub checked_at_unix: i64,
}

// ---------------------------------------------------------------- pure rules

/// The limit from an environment value: a positive whole number of bytes, else the default.
pub fn parse_limit(value: Option<&str>) -> i64 {
    value
        .and_then(|v| v.trim().parse::<i64>().ok())
        .filter(|n| *n > 0)
        .unwrap_or(DEFAULT_LIMIT_BYTES)
}

/// The limit in force (the default unless `LIMIT_ENV` holds a valid number).
pub fn limit_bytes() -> i64 {
    parse_limit(std::env::var(LIMIT_ENV).ok().as_deref())
}

/// `used / limit` in whole percent, rounded down. A limit below 1 counts as 1 and a negative
/// size as 0, so nothing divides by zero; 128-bit arithmetic cannot overflow.
pub fn percent_of(used: i64, limit: i64) -> i64 {
    let used = used.max(0) as i128;
    let limit = limit.max(1) as i128;
    let percent = used * 100 / limit;
    percent.min(i64::MAX as i128) as i64
}

/// Ok / Warning / Critical for a size and a limit. Exactly 70 % is already a warning.
pub fn level_for(used: i64, limit: i64) -> StorageLevel {
    let percent = percent_of(used, limit);
    if percent >= CRITICAL_PERCENT {
        StorageLevel::Critical
    } else if percent >= WARN_PERCENT {
        StorageLevel::Warning
    } else {
        StorageLevel::Ok
    }
}

pub fn assess(usage: &StorageUsage, limit_bytes: i64, now_unix: i64) -> StorageStatus {
    StorageStatus {
        level: level_for(usage.database_bytes, limit_bytes),
        used_bytes: usage.database_bytes,
        limit_bytes,
        percent: percent_of(usage.database_bytes, limit_bytes),
        change_log_bytes: usage.change_log_bytes,
        checked_at_unix: now_unix,
    }
}

/// "1.4 GB", "350.0 MB", "12.0 KB", "900 B" (1024-based, one decimal), for the log.
pub fn human_bytes(n: i64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut value = n.max(0) as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{} B", n.max(0))
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// The log line for a new answer, or `None` when nothing changed that is worth a line: a line is
/// written when the level becomes Warning or Critical (or is that on the first check), and once
/// when it falls back to Ok.
pub fn log_line(previous: Option<StorageLevel>, status: &StorageStatus) -> Option<String> {
    if previous == Some(status.level) {
        return None;
    }
    let sizes = format!("{} of {}", human_bytes(status.used_bytes), human_bytes(status.limit_bytes));
    match status.level {
        StorageLevel::Ok => previous.map(|_| format!("[sync] cloud storage is back under {WARN_PERCENT}% ({sizes})")),
        StorageLevel::Warning => Some(format!("[sync] cloud storage is {}% full ({sizes})", status.percent)),
        StorageLevel::Critical => Some(format!(
            "[sync] cloud storage is almost full: {}% ({sizes}); sync stops working when it is full",
            status.percent
        )),
    }
}

// ---------------------------------------------------------------- scheduling

/// What the monitor remembers between cycles (in memory only).
#[derive(Debug)]
pub struct Monitor {
    next_due: Option<i64>,
    /// `host:port/dbname` the stored answer belongs to.
    target: Option<String>,
    latest: Option<StorageStatus>,
}

impl Monitor {
    pub const fn new() -> Monitor {
        Monitor { next_due: None, target: None, latest: None }
    }

    /// A different server drops the old answer and the schedule.
    fn switch_target(&mut self, target: &str) {
        if self.target.as_deref() != Some(target) {
            *self = Monitor { target: Some(target.to_string()), ..Monitor::new() };
        }
    }

    fn is_due(&self, now_unix: i64) -> bool {
        self.next_due.map_or(true, |t| now_unix >= t)
    }

    fn finish(&mut self, now_unix: i64, result: &Result<StorageStatus, String>) {
        self.next_due = Some(now_unix.saturating_add(CHECK_EVERY_SECS));
        if let Ok(status) = result {
            self.latest = Some(status.clone());
        }
    }

    pub fn latest(&self) -> Option<StorageStatus> {
        self.latest.clone()
    }
}

/// One finished check: the new answer (or the failure text) and the level before it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    pub result: Result<StorageStatus, String>,
    pub previous_level: Option<StorageLevel>,
}

/// Ask the server if a check is due. `None` = not due, nothing was asked. A failure keeps the
/// older answer (its `checked_at_unix` shows how old it is) and is returned, never raised.
/// The lock is never held while waiting for the network.
pub async fn run_if_due<T: SyncTransport>(
    transport: &T,
    monitor: &Mutex<Monitor>,
    target: &str,
    limit_bytes: i64,
    now_unix: i64,
) -> Option<Check> {
    let previous_level = {
        let mut guard = monitor.lock().unwrap_or_else(|e| e.into_inner());
        guard.switch_target(target);
        if !guard.is_due(now_unix) {
            return None;
        }
        let level = guard.latest.as_ref().map(|s| s.level);
        level
    };
    let result = transport
        .storage_usage()
        .await
        .map(|usage| assess(&usage, limit_bytes, now_unix))
        .map_err(|e| e.to_string());
    monitor.lock().unwrap_or_else(|e| e.into_inner()).finish(now_unix, &result);
    Some(Check { result, previous_level })
}

static MONITOR: Mutex<Monitor> = Mutex::new(Monitor::new());

/// The newest answer for the server the app is syncing with (`None` until the first check).
pub fn latest() -> Option<StorageStatus> {
    MONITOR.lock().unwrap_or_else(|e| e.into_inner()).latest()
}

/// Called by the manager after a clean cycle. `target` names the server (`host:port/dbname`).
/// Writes one log line when something is worth saying; never returns an error.
pub async fn after_good_cycle<T: SyncTransport>(transport: &T, target: &str) {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let Some(check) = run_if_due(transport, &MONITOR, target, limit_bytes(), now).await else {
        return;
    };
    match &check.result {
        Ok(status) => {
            if let Some(line) = log_line(check.previous_level, status) {
                eprintln!("{line}");
            }
        }
        Err(e) => eprintln!("[sync] cloud storage check failed (tries again in an hour): {e}"),
    }
}

/// Test helper for other modules: put an answer in the shared monitor / empty it.
#[cfg(test)]
pub(crate) fn set_latest_for_test(status: Option<StorageStatus>) {
    let mut guard = MONITOR.lock().unwrap_or_else(|e| e.into_inner());
    *guard = Monitor::new();
    guard.latest = status;
}

// ---------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;
    use crate::errors::{AppError, AppResult};
    use crate::sync::transport::{PullPage, PushBatch, PushResponse};
    use std::sync::Mutex as StdMutex;

    const GB: i64 = 1024 * 1024 * 1024;

    fn usage(db: i64) -> StorageUsage {
        StorageUsage { database_bytes: db, change_log_bytes: db / 4 }
    }

    /// A server that answers `storage_usage` from a script and counts the calls.
    struct Fake {
        script: StdMutex<Vec<AppResult<StorageUsage>>>,
        calls: StdMutex<u32>,
    }

    impl Fake {
        fn new(script: Vec<AppResult<StorageUsage>>) -> Fake {
            Fake { script: StdMutex::new(script), calls: StdMutex::new(0) }
        }
        fn calls(&self) -> u32 {
            *self.calls.lock().unwrap()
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
        async fn storage_usage(&self) -> AppResult<StorageUsage> {
            *self.calls.lock().unwrap() += 1;
            let mut s = self.script.lock().unwrap();
            if s.is_empty() { Ok(usage(GB)) } else { s.remove(0) }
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
    fn the_limit_and_the_thresholds_are_the_documented_ones() {
        assert_eq!(DEFAULT_LIMIT_BYTES, 2_147_483_648);
        assert_eq!((WARN_PERCENT, CRITICAL_PERCENT), (70, 90));
        assert_eq!(CHECK_EVERY_SECS, 3_600);
    }

    #[test]
    fn the_levels_switch_exactly_at_70_and_90_percent_of_the_limit() {
        let limit = 1_000_000;
        assert_eq!(level_for(0, limit), StorageLevel::Ok);
        assert_eq!(level_for(699_999, limit), StorageLevel::Ok, "69.9999 % is not a warning");
        assert_eq!(level_for(700_000, limit), StorageLevel::Warning, "exactly 70 % warns");
        assert_eq!(level_for(899_999, limit), StorageLevel::Warning);
        assert_eq!(level_for(900_000, limit), StorageLevel::Critical, "exactly 90 % is urgent");
        assert_eq!(level_for(limit, limit), StorageLevel::Critical);
        assert_eq!(level_for(limit * 3, limit), StorageLevel::Critical, "over the limit is still critical");
        // On the real 2 GiB: the byte where it flips.
        let warn_at = DEFAULT_LIMIT_BYTES * 70 / 100; // 1,503,238,553.6 -> the first whole byte at or above is +1
        assert_eq!(level_for(warn_at, DEFAULT_LIMIT_BYTES), StorageLevel::Ok);
        assert_eq!(level_for(warn_at + 1, DEFAULT_LIMIT_BYTES), StorageLevel::Warning);
    }

    #[test]
    fn the_shown_percent_and_the_level_never_disagree() {
        let limit = 1_000_003; // an awkward limit
        let mut seen_warning = false;
        for used in (0..=limit + 10).step_by(997) {
            let p = percent_of(used, limit);
            let level = level_for(used, limit);
            assert_eq!(level == StorageLevel::Ok, p < WARN_PERCENT, "used {used}, {p}%");
            assert_eq!(level == StorageLevel::Critical, p >= CRITICAL_PERCENT, "used {used}, {p}%");
            seen_warning |= level == StorageLevel::Warning;
        }
        assert!(seen_warning);
        assert_eq!(percent_of(1_500_000_000, DEFAULT_LIMIT_BYTES), 69, "rounded down");
        assert_eq!(percent_of(GB, DEFAULT_LIMIT_BYTES), 50);
    }

    #[test]
    fn odd_numbers_cannot_panic_or_overflow() {
        assert_eq!(percent_of(5, 0), 500, "a zero limit counts as 1 byte");
        assert_eq!(percent_of(-5, 100), 0);
        assert_eq!(level_for(-1, -1), StorageLevel::Ok);
        assert_eq!(level_for(i64::MAX, 1), StorageLevel::Critical);
        assert_eq!(percent_of(i64::MAX, 1), i64::MAX, "capped, not wrapped");
        assert_eq!(level_for(i64::MAX, i64::MAX), StorageLevel::Critical);
        assert_eq!(human_bytes(-4), "0 B");
    }

    #[test]
    fn the_limit_can_be_replaced_for_a_manual_test_but_only_by_a_good_number() {
        assert_eq!(parse_limit(None), DEFAULT_LIMIT_BYTES);
        assert_eq!(parse_limit(Some("10000000")), 10_000_000);
        assert_eq!(parse_limit(Some("  10000000\n")), 10_000_000);
        for bad in ["", "abc", "0", "-5", "1.5", "2GB", "99999999999999999999"] {
            assert_eq!(parse_limit(Some(bad)), DEFAULT_LIMIT_BYTES, "{bad:?}");
        }
    }

    #[test]
    fn human_sizes_read_naturally() {
        assert_eq!(human_bytes(900), "900 B");
        assert_eq!(human_bytes(12 * 1024), "12.0 KB");
        assert_eq!(human_bytes(350 * 1024 * 1024), "350.0 MB");
        assert_eq!(human_bytes(DEFAULT_LIMIT_BYTES), "2.0 GB");
        assert_eq!(human_bytes(GB + GB * 4 / 10), "1.4 GB");
    }

    #[test]
    fn assess_carries_the_numbers_and_the_time() {
        let s = assess(&StorageUsage { database_bytes: 1_600_000_000, change_log_bytes: 400_000_000 }, DEFAULT_LIMIT_BYTES, 1_800_000_000);
        assert_eq!(s.level, StorageLevel::Warning);
        assert_eq!((s.used_bytes, s.limit_bytes, s.percent), (1_600_000_000, DEFAULT_LIMIT_BYTES, 74));
        assert_eq!((s.change_log_bytes, s.checked_at_unix), (400_000_000, 1_800_000_000));
    }

    #[test]
    fn the_status_json_has_the_fields_the_screen_reads_and_nothing_secret() {
        let s = assess(&usage(GB * 19 / 10), DEFAULT_LIMIT_BYTES, 1_800_000_000);
        let json = serde_json::to_value(&s).unwrap();
        assert_eq!(json["level"], "critical");
        let mut keys: Vec<&str> = json.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, ["change_log_bytes", "checked_at_unix", "level", "limit_bytes", "percent", "used_bytes"]);
        assert_eq!(serde_json::to_value(StorageLevel::Ok).unwrap(), "ok");
        assert_eq!(serde_json::to_value(StorageLevel::Warning).unwrap(), "warning");
    }

    #[test]
    fn log_lines_appear_only_when_the_level_changes() {
        let limit = 1_000_000; // round numbers: 800,000 is exactly 80 %
        let warn = assess(&usage(800_000), limit, 1);
        let crit = assess(&usage(950_000), limit, 1);
        let fine = assess(&usage(500_000), limit, 1);
        assert!(log_line(None, &warn).unwrap().contains("80% full"));
        assert!(log_line(None, &warn).unwrap().contains("of 976.6 KB"), "the sizes are in the line");
        assert_eq!(log_line(Some(StorageLevel::Warning), &warn), None, "same level: quiet");
        assert!(log_line(Some(StorageLevel::Warning), &crit).unwrap().contains("almost full"));
        assert!(log_line(Some(StorageLevel::Critical), &warn).unwrap().contains("80% full"));
        assert_eq!(log_line(None, &fine), None, "healthy on the first look: quiet");
        assert_eq!(log_line(Some(StorageLevel::Ok), &fine), None);
        assert!(log_line(Some(StorageLevel::Warning), &fine).unwrap().contains("back under 70%"));
    }

    #[tokio::test]
    async fn it_asks_the_first_time_then_at_most_once_an_hour() {
        let monitor = Mutex::new(Monitor::new());
        let t = Fake::new(vec![Ok(usage(GB)), Ok(usage(GB * 16 / 10))]);

        let first = run_if_due(&t, &monitor, "h:5432/db", DEFAULT_LIMIT_BYTES, 10_000).await.expect("due the first time");
        assert_eq!(first.result.as_ref().unwrap().level, StorageLevel::Ok);
        assert_eq!(first.previous_level, None);
        assert_eq!(t.calls(), 1);

        assert!(run_if_due(&t, &monitor, "h:5432/db", DEFAULT_LIMIT_BYTES, 10_000 + CHECK_EVERY_SECS - 1).await.is_none());
        assert_eq!(t.calls(), 1, "nothing was asked inside the hour");

        let second = run_if_due(&t, &monitor, "h:5432/db", DEFAULT_LIMIT_BYTES, 10_000 + CHECK_EVERY_SECS).await.expect("due after an hour");
        assert_eq!(second.result.as_ref().unwrap().level, StorageLevel::Warning);
        assert_eq!(second.previous_level, Some(StorageLevel::Ok));
        assert_eq!(t.calls(), 2);
        let latest = monitor.lock().unwrap().latest().expect("kept");
        assert_eq!((latest.level, latest.checked_at_unix), (StorageLevel::Warning, 10_000 + CHECK_EVERY_SECS));
    }

    #[tokio::test]
    async fn the_small_test_limit_turns_a_normal_database_into_a_warning() {
        // The manual check of the task: same server answer, tiny limit.
        let monitor = Mutex::new(Monitor::new());
        let t = Fake::new(vec![Ok(StorageUsage { database_bytes: 8_500_000, change_log_bytes: 100_000 })]);
        let limit = parse_limit(Some("10000000"));
        let check = run_if_due(&t, &monitor, "h:5432/db", limit, 5).await.unwrap();
        let status = check.result.unwrap();
        assert_eq!((status.level, status.percent, status.limit_bytes), (StorageLevel::Warning, 85, 10_000_000));
    }

    #[tokio::test]
    async fn a_failure_keeps_the_older_answer_is_reported_not_raised_and_waits_an_hour() {
        let monitor = Mutex::new(Monitor::new());
        let t = Fake::new(vec![Ok(usage(GB * 16 / 10)), Err(AppError::Sync("could not connect to h:1: refused".into())), Ok(usage(GB))]);

        run_if_due(&t, &monitor, "h:5432/db", DEFAULT_LIMIT_BYTES, 1_000).await.unwrap();
        let failed = run_if_due(&t, &monitor, "h:5432/db", DEFAULT_LIMIT_BYTES, 1_000 + CHECK_EVERY_SECS).await.unwrap();
        assert!(failed.result.unwrap_err().contains("could not connect"));
        assert_eq!(failed.previous_level, Some(StorageLevel::Warning));
        let kept = monitor.lock().unwrap().latest().expect("older answer kept");
        assert_eq!((kept.level, kept.checked_at_unix), (StorageLevel::Warning, 1_000));

        assert!(run_if_due(&t, &monitor, "h:5432/db", DEFAULT_LIMIT_BYTES, 1_000 + CHECK_EVERY_SECS + 60).await.is_none(), "not hammered after a failure");
        let again = run_if_due(&t, &monitor, "h:5432/db", DEFAULT_LIMIT_BYTES, 1_000 + 2 * CHECK_EVERY_SECS).await.unwrap();
        assert_eq!(again.result.unwrap().level, StorageLevel::Ok);
    }

    #[tokio::test]
    async fn another_server_drops_the_old_answer_and_is_asked_at_once() {
        let monitor = Mutex::new(Monitor::new());
        let t = Fake::new(vec![Ok(usage(GB * 19 / 10)), Ok(usage(GB / 10))]);

        run_if_due(&t, &monitor, "old-host:5432/natra", DEFAULT_LIMIT_BYTES, 100).await.unwrap();
        assert_eq!(monitor.lock().unwrap().latest().unwrap().level, StorageLevel::Critical);

        let check = run_if_due(&t, &monitor, "new-host:5432/natra", DEFAULT_LIMIT_BYTES, 101).await.expect("asked at once, the hour has not passed");
        assert_eq!(check.previous_level, None, "the old server's level is not the new server's");
        assert_eq!(check.result.unwrap().level, StorageLevel::Ok);
        assert_eq!(monitor.lock().unwrap().latest().unwrap().level, StorageLevel::Ok);
        assert_eq!(t.calls(), 2);
    }

    #[tokio::test]
    async fn a_failing_first_check_leaves_nothing_to_show() {
        let monitor = Mutex::new(Monitor::new());
        let check = run_if_due(&Plain, &monitor, "h:5432/db", DEFAULT_LIMIT_BYTES, 7).await.unwrap();
        assert!(check.result.unwrap_err().contains("cannot report its size"));
        assert_eq!(monitor.lock().unwrap().latest(), None);
    }

    #[tokio::test]
    async fn an_absurd_clock_cannot_overflow_the_schedule() {
        let monitor = Mutex::new(Monitor::new());
        let t = Fake::new(vec![]);
        run_if_due(&t, &monitor, "h:1/d", DEFAULT_LIMIT_BYTES, i64::MAX).await.unwrap();
        assert!(run_if_due(&t, &monitor, "h:1/d", DEFAULT_LIMIT_BYTES, 0).await.is_none());
    }
}
