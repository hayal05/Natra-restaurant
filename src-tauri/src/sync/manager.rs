//! Runs one full sync cycle (push then pull) and the periodic background loop that drives
//! it automatically when sync is enabled.
//!
//! `run_once` is the glue: it checks that sync is on, reads the saved connection (host, user,
//! password from the credential store, the imported CA certificate), opens the TLS connection,
//! binds it to this restaurant and device (`bound::BoundTransport`) and hands it to
//! `cycle::run_cycle`, which does the push-then-pull itself (P3-22). Nothing is held across a
//! network call except the open connection: the database lock is taken only for short local reads
//! and writes.
//!
//! LOOP (P3-23): every `SYNC_INTERVAL` (30 s) the loop runs `run_once`. Only one cycle runs at a
//! time: `run_once` takes `CYCLE_RUNNING` (a flag with an RAII guard), and a second caller (the
//! loop while a manual `sync_now` runs, or the reverse) gets a report with `busy = true` instead of
//! starting a parallel push. After a failed cycle the loop waits with the backoff of `retry`
//! (`after_cycle`); a refusal retrying cannot fix stops the loop until the app restarts.
//!
//! OFFLINE (P3-24): the connect gives up after 15 s (`postgres.rs`), each server call after 60 s
//! (`bound.rs`), a whole cycle after 10 min; all three are ordinary transient errors, so the
//! backoff above applies and the app just stays offline-first.
//!
//! DATABASE VERSION (P3-25): every cycle starts with the `schema_version()` check in `cycle.rs`.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::{AppHandle, Manager};

use crate::database::Db;
use crate::errors::{AppError, AppResult};
use crate::license::state::{LicenseState, LicenseStatus, CODE_REVOKED};
use crate::services::settings_service;

use super::bound::BoundTransport;
use super::config;
use super::credentials::{PasswordStore, PasswordStoreState};
use super::cycle;
use super::postgres::{ConnectParams, PostgresTransport};
use super::retry::{self, FailureKind, RetryState};

/// How often the background loop attempts a sync cycle while the app
/// is open. Deliberately not configurable from the UI (yet) — this is
/// a restaurant POS, not a chat app; 30 s keeps a second
/// device close behind; failures back off (see `retry`), so an offline
/// device does not hammer the network.
const SYNC_INTERVAL: Duration = Duration::from_secs(30);

/// A whole cycle (many batches and pages) may take this long at most.
const CYCLE_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// True while a cycle runs (loop or `sync_now`).
static CYCLE_RUNNING: AtomicBool = AtomicBool::new(false);

/// Held for the length of one cycle; releases the flag on drop, also on an early return or panic.
struct CycleGuard;

impl CycleGuard {
    fn try_acquire() -> Option<CycleGuard> {
        CYCLE_RUNNING
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .ok()
            .map(|_| CycleGuard)
    }
}

impl Drop for CycleGuard {
    fn drop(&mut self) {
        CYCLE_RUNNING.store(false, Ordering::SeqCst);
    }
}

/// Outcome of one sync cycle, returned to the frontend by the
/// `sync_now` command so a "Sync" button can show something more
/// useful than a spinner.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SyncReport {
    /// False when sync is switched off (nothing was attempted).
    pub ran: bool,
    /// Outbox entries the server accepted this cycle.
    pub pushed: usize,
    /// Entries a server rule refused (or damaged ones that were not sent); they are listed by
    /// `sync_problems` and retried or parked by the outbox rules.
    pub rejected: usize,
    /// Changes from the other devices read and applied this cycle.
    pub pulled: usize,
    /// Why the cycle ended early, in words for the person. What was done before it stays counted.
    pub error: Option<String>,
    /// Set when retrying cannot help (the server refused the whole batch for a setup reason,
    /// e.g. `device_belongs_to_other_restaurant`): the loop must stop until the setup changes.
    pub stop_code: Option<String>,
    /// Another cycle was already running, so this call did nothing (`ran` is false).
    pub busy: bool,
    /// Outbox entries still waiting to be sent after this cycle (set whenever `ran`).
    pub pending: i64,
    /// Outbox entries parked as failed: they need attention (`sync_problems`, retry button).
    pub failed: i64,
    /// The optional online check (P4-32) found that the cloud revoked this license. Not sent to the screen:
    /// the caller locks the app (`lock_if_revoked`) and the next command says so.
    #[serde(skip)]
    pub license_revoked: bool,
}

impl SyncReport {
    fn disabled() -> Self {
        SyncReport::default()
    }

    fn busy() -> Self {
        SyncReport { busy: true, ..SyncReport::default() }
    }

    pub(crate) fn failed(err: &AppError) -> Self {
        let mut report = SyncReport { ran: true, ..SyncReport::default() };
        report.fail(err);
        report
    }

    /// Record `err` as the reason the cycle ended; a refusal retrying cannot fix also sets `stop_code`.
    pub(crate) fn fail(&mut self, err: &AppError) {
        self.error = Some(err.to_string());
        if let FailureKind::Permanent { code } = retry::classify(err) {
            self.stop_code = Some(code);
        }
    }
}

/// The license id of the ACTIVE key, the only thing the online check needs; `None` when nothing is active.
pub fn active_license_id(state: &LicenseState) -> Option<String> {
    match state.status() {
        LicenseStatus::Active(payload) => Some(payload.id),
        _ => None,
    }
}

/// Act on a revocation found by the online check (P4-32): remember the id in the marker file (so a restart and
/// a re-login stay locked) and lock the running app. Returns true when it locked. A marker that cannot be
/// written is logged; the lock in memory still applies, and the next online check finds the revocation again.
pub fn lock_if_revoked(report: &SyncReport, state: &LicenseState, app_data_dir: &Path) -> bool {
    if !report.license_revoked {
        return false;
    }
    if let Some(id) = active_license_id(state) {
        if let Err(e) = crate::license::revoked::mark_revoked(app_data_dir, &id) {
            eprintln!("[sync] could not save the license revocation: {e}");
        }
    }
    state.set(LicenseStatus::Locked(CODE_REVOKED.to_string()));
    eprintln!("[sync] the cloud revoked this license; the app is locked until a new key is activated");
    true
}

/// Start the background loop as a fire-and-forget task on Tauri's
/// async runtime. Called once from `lib.rs`'s `setup()`; the loop
/// checks `settings.sync_enabled` on every tick, so enabling/disabling
/// sync from the Settings page takes effect on the next tick without
/// needing to restart the loop itself.
pub fn start_background(app: AppHandle) {
    crate::supervise::spawn_supervised("sync loop", move || {
        let app = app.clone();
        async move {
        let mut interval = tokio::time::interval(SYNC_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let started = Instant::now();
        let mut state = RetryState::new();
        let mut stop_logged = false;
        loop {
            interval.tick().await;
            if let Some(code) = state.stopped_by() {
                if !stop_logged {
                    eprintln!("[sync] stopped until the app restarts: {code}");
                    stop_logged = true;
                }
                continue;
            }
            if !state.is_due(started.elapsed()) {
                continue;
            }
            // P4-33: a locked or unactivated app does not talk to the cloud. The commands are
            // gated already; this closes the one path that needs no command. It is checked every
            // tick, so activating a key (or fixing the clock and restarting) resumes sync by itself.
            if !app.state::<crate::license::state::LicenseState>().is_active() {
                continue;
            }
            let dir = match app.path().app_data_dir() {
                Ok(dir) => dir,
                Err(e) => {
                    eprintln!("[sync] could not find the app data folder: {e}");
                    continue;
                }
            };
            let db = app.state::<Db>();
            let store = app.state::<PasswordStoreState>();
            let license = app.state::<LicenseState>();
            let license_id = active_license_id(&license);
            match run_once_checking(&db, store.0.as_ref(), &dir, license_id.as_deref()).await {
                Ok(report) => {
                    lock_if_revoked(&report, &license, &dir);
                    if let Some(line) = log_line(&report) {
                        eprintln!("{line}");
                    }
                    after_cycle(&mut state, &report, started.elapsed(), jitter_unit());
                }
                Err(e) => eprintln!("[sync] could not read settings: {e}"),
            }
        }
        }
    });
}

/// The one log line of a cycle, or `None` when there is nothing worth saying (sync off, or a
/// cycle that was skipped because another one runs).
pub(crate) fn log_line(report: &SyncReport) -> Option<String> {
    if !report.ran {
        return None;
    }
    Some(match &report.error {
        Some(err) => format!("[sync] cycle failed: {err}"),
        None => format!(
            "[sync] pushed {} rejected {} pulled {}",
            report.pushed, report.rejected, report.pulled
        ),
    })
}

/// Feed the result of a cycle to the retry state: success resets it, a failed cycle (an error,
/// or only rule rejections with nothing accepted) schedules the next try with backoff, and a
/// refusal retrying cannot fix (`stop_code`) stops the loop. A cycle that did not run changes nothing.
pub(crate) fn after_cycle(state: &mut RetryState, report: &SyncReport, now: Duration, jitter: f64) {
    if !report.ran {
        return;
    }
    if let Some(code) = &report.stop_code {
        let text = report.error.clone().unwrap_or_default();
        state.on_call_error(&AppError::Sync(format!("{code}: {text}")), now, jitter);
    } else if report.error.is_some() || (report.rejected > 0 && report.pushed == 0) {
        state.on_failure(now, jitter);
    } else {
        state.on_success();
    }
}

/// A number in 0..=1 that differs between devices and runs (spreads retries); no random crate needed.
fn jitter_unit() -> f64 {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(500_000_000);
    f64::from(nanos % 1000) / 999.0
}

/// Everything a cycle needs that comes from this device, gathered while the database lock is held.
struct Ready {
    params: ConnectParams,
    ca: Vec<u8>,
    restaurant_id: String,
    device_id: String,
}

/// `Ok(None)` = sync is switched off. `Err` = it is on but cannot start (no saved connection, no
/// password, no CA certificate, no restaurant id): the message tells the person what to do.
fn prepare(db: &Db, store: &dyn PasswordStore, app_data_dir: &Path) -> AppResult<Option<Ready>> {
    let conn = db.lock();
    let settings = settings_service::get_settings(&conn)?;
    if !settings.sync_enabled {
        return Ok(None);
    }
    let params = config::connect_params(&conn, store)?.ok_or_else(|| {
        AppError::Sync("sync is on but no connection is saved; enter it in Settings > Sync".into())
    })?;
    let ca = config::load_ca(app_data_dir)?;
    let restaurant_id = settings
        .restaurant_id
        .filter(|v| !v.is_empty())
        .ok_or_else(|| AppError::Sync("this device has no restaurant id yet".into()))?;
    let device_id = settings
        .device_id
        .filter(|v| !v.is_empty())
        .ok_or_else(|| AppError::Sync("this device has no device id".into()))?;
    Ok(Some(Ready { params, ca, restaurant_id, device_id }))
}

/// Run exactly one push+pull cycle right now. Used by both the
/// background loop and the manual `sync_now` command — a manual sync
/// is just this function called out of band.
///
/// The report (P3-26) says what was pushed, rejected and pulled, why it ended early if it did,
/// and how much is still pending or parked as failed.
///
/// `Err` only when the local settings cannot be read. Every sync problem (nothing saved yet,
/// no network, refused login, a rule) comes back inside the report.
pub async fn run_once(db: &Db, store: &dyn PasswordStore, app_data_dir: &Path) -> AppResult<SyncReport> {
    run_once_checking(db, store, app_data_dir, None).await
}

/// `run_once`, plus the optional online license check (P4-32) when `license_id` is the id of the ACTIVE key:
/// after a clean cycle, at most once an hour, the cloud is asked about it. A revocation comes back as
/// `report.license_revoked`; acting on it is `lock_if_revoked`. `None` = no check (what tests use).
pub async fn run_once_checking(
    db: &Db,
    store: &dyn PasswordStore,
    app_data_dir: &Path,
    license_id: Option<&str>,
) -> AppResult<SyncReport> {
    let mut report = run_once_inner(db, store, app_data_dir, license_id).await?;
    if report.ran {
        with_backlog(db, &mut report);
        record_cycle(&report);
    }
    Ok(report)
}

/// How the most recent cycle that actually ran ended (loop or "Sync now"), kept in memory for
/// the header indicator (P3-34) and the Sync card (P3-35). Not saved: after a restart the
/// indicator shows "starting" until the first cycle finishes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LastCycle {
    /// When the cycle ended, seconds since 1970 (UTC).
    pub at_unix: i64,
    pub pushed: usize,
    pub rejected: usize,
    pub pulled: usize,
    pub pending: i64,
    pub failed: i64,
    /// Why the cycle ended early, in words for the person; `None` = it completed.
    pub error: Option<String>,
    /// Retrying cannot help (setup problem); see `SyncReport::stop_code`.
    pub stop_code: Option<String>,
    /// The error is about reaching the server (no internet, host down, timeout), not about what
    /// the server said. The header shows "Offline" for these and "Error" for the rest.
    pub offline: bool,
    /// What kind of failure it was (`error_kind`), `None` when the cycle completed. The screens
    /// use it to say what to do: "credentials", "app_update", "database_update", "certificate",
    /// "offline" or "other".
    pub kind: Option<&'static str>,
}

impl LastCycle {
    pub(crate) fn from_report(report: &SyncReport, at_unix: i64) -> Self {
        let kind = report.error.as_deref().map(|e| error_kind(e, report.stop_code.as_deref()));
        LastCycle {
            at_unix,
            pushed: report.pushed,
            rejected: report.rejected,
            pulled: report.pulled,
            pending: report.pending,
            failed: report.failed,
            error: report.error.clone(),
            stop_code: report.stop_code.clone(),
            offline: kind == Some("offline"),
            kind,
        }
    }
}

/// Sort a failed cycle's error text into what the person should do about it (P3-36). Order
/// matters: a refused login or a certificate problem also starts with "could not connect to".
///   credentials      the database refused the user name or password -> enter them again
///   certificate      the server certificate does not match the imported CA -> import the right one
///   database_name    the server answered but has no database of that name -> fix the name
///   tls              the server does not offer TLS on that port -> check host and port
///   app_update       a change came from a newer version of the app -> update NATRA here
///   database_update  the cloud database is older than this app needs -> administrator applies files
///   permission       the account may not call the NATRA functions -> administrator fixes the grants
///   offline          the server could not be reached -> nothing to do, it retries by itself
///   other            anything else: the words are shown as they are
/// A `stop_code` (a refusal the server will repeat, e.g. another restaurant's device) is never
/// "offline"; it is "other" and shown with its words.
pub(crate) fn error_kind(error: &str, stop_code: Option<&str>) -> &'static str {
    let e = error.to_lowercase();
    if e.contains("password was refused")
        || e.contains("password authentication failed")
        || e.contains("authentication failed")
    {
        "credentials"
    } else if e.contains("not signed by the imported ca")
        || e.contains("invalid peer certificate")
        || e.contains("certificate expired")
        || e.contains("not valid for name")
    {
        "certificate"
    } else if e.contains("does not exist on that server") {
        "database_name"
    } else if e.contains("tls handshake failed") {
        "tls"
    } else if e.contains("update the app") {
        "app_update"
    } else if e.contains("this app needs version")
        || e.contains("setup is not installed")
        || e.contains("functions are missing")
    {
        "database_update"
    } else if e.contains("may not call the natra functions") {
        "permission"
    } else if e.contains("disk full:") {
        "disk_full"
    } else if e.contains("database busy:") {
        "database_busy"
    } else if stop_code.is_none() && looks_offline(error) {
        "offline"
    } else {
        "other"
    }
}

/// True for the wording the sync client uses when the server could not be reached (see
/// `postgres.rs` connect errors and `bound::with_timeout`). Everything else (rule refusals,
/// wrong password, old database version) is a real error, not "offline".
pub(crate) fn looks_offline(error: &str) -> bool {
    let e = error.to_lowercase();
    (e.contains("could not connect to")
        && !e.contains("password authentication failed")
        && !e.contains("password was refused")
        && !e.contains("does not exist on that server")
        && !e.contains("tls handshake failed")
        && !e.contains("certificate"))
        || e.contains("no answer within")
        || e.contains("timed out after")
        || e.contains("internet connection")
}

static LAST_CYCLE: std::sync::Mutex<Option<LastCycle>> = std::sync::Mutex::new(None);

fn record_cycle(report: &SyncReport) {
    let at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    if let Ok(mut last) = LAST_CYCLE.lock() {
        *last = Some(LastCycle::from_report(report, at));
    }
}

/// What the header indicator needs, in one call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SyncStatus {
    /// Sync is switched on for this device (`settings.sync_enabled`).
    pub enabled: bool,
    /// A cycle is running right now.
    pub running: bool,
    /// The last finished cycle since the app started, if any.
    pub last: Option<LastCycle>,
    /// How full the cloud database is (P5-11), from the hourly check after a clean cycle. `None`
    /// while sync is off, before the first check, or when no check has worked yet.
    pub storage: Option<super::storage_monitor::StorageStatus>,
}

/// Read the status. Cheap: one settings read and two in-memory reads.
pub fn status(db: &Db) -> AppResult<SyncStatus> {
    let enabled = {
        let conn = db.lock();
        settings_service::get_settings(&conn)?.sync_enabled
    };
    let last = LAST_CYCLE.lock().ok().and_then(|l| l.clone());
    let storage = if enabled { super::storage_monitor::latest() } else { None };
    Ok(SyncStatus { enabled, running: CYCLE_RUNNING.load(Ordering::SeqCst), last, storage })
}

/// Add the outbox backlog to a finished report, so "Sync now" can say what is still open even
/// when the cycle failed. A failed count is left at 0 rather than failing the report.
fn with_backlog(db: &Db, report: &mut SyncReport) {
    let conn = db.lock();
    match super::queue::counts(&conn) {
        Ok(c) => {
            report.pending = c.pending;
            report.failed = c.failed;
        }
        Err(e) => eprintln!("[sync] could not count the outbox: {e}"),
    }
}

async fn run_once_inner(
    db: &Db,
    store: &dyn PasswordStore,
    app_data_dir: &Path,
    license_id: Option<&str>,
) -> AppResult<SyncReport> {
    // One cycle at a time. Taken first, so a second caller never reads settings or connects.
    let Some(_guard) = CycleGuard::try_acquire() else {
        return Ok(SyncReport::busy());
    };
    let ready = match prepare(db, store, app_data_dir) {
        Ok(Some(ready)) => ready,
        Ok(None) => return Ok(SyncReport::disabled()),
        Err(e @ AppError::Sync(_)) | Err(e @ AppError::Validation(_)) => return Ok(SyncReport::failed(&e)),
        Err(e) => return Err(e),
    };

    let pg = match PostgresTransport::connect(&ready.params, &ready.ca).await {
        Ok(pg) => pg,
        Err(e) => return Ok(SyncReport::failed(&e)),
    };
    // Names the server for the storage monitor, so its numbers never belong to another database.
    let target = format!("{}:{}/{}", ready.params.host, ready.params.port, ready.params.dbname);
    let transport = BoundTransport::new(pg, ready.restaurant_id, ready.device_id);
    // Last line of defence: calls have their own limits, but a cycle must never hold the
    // one-cycle flag forever. Cancelling at an await point is safe: local writes are single
    // synchronous transactions, an unrecorded push is resent (idempotent), an unapplied pull is
    // read again from the old cursor.
    match tokio::time::timeout(CYCLE_TIMEOUT, cycle::run_cycle(db, &transport)).await {
        Ok(mut report) => {
            // Housekeeping after a clean cycle only (P5-10c, P5-11, P4-32): never changes the sync
            // numbers, and a failure there is logged, not shown as a sync error.
            if report.error.is_none() && report.stop_code.is_none() {
                let _ = super::retention::after_good_cycle(&transport).await;
                super::storage_monitor::after_good_cycle(&transport, &target).await;
                if let Some(id) = license_id {
                    if super::license_check::after_good_cycle(&transport, id).await == super::license_check::Outcome::Revoked {
                        report.license_revoked = true;
                    }
                }
            }
            Ok(report)
        }
        Err(_) => Ok(SyncReport::failed(&AppError::Sync(format!(
            "the sync cycle took longer than {} minutes and was stopped; it continues next time",
            CYCLE_TIMEOUT.as_secs() / 60
        )))),
    }
}

#[cfg(test)]
mod revocation_tests {
    //! P4-32: what the manager does with the online check's verdict. The cloud call itself is tested in
    //! `license_check.rs` and `transport.rs`; the real Postgres function in `postgres/tests/025_*`.
    use super::*;
    use crate::license::state::check_startup;
    use crate::license::store::save_key;
    use std::path::PathBuf;

    const VECTORS: &str = include_str!("../../../tests/license_vectors.json");
    const MACHINE: &str = "7K2M-9QXD-4TPA-H3WZ";

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("natra-manager-revoked-{}-{}", tag, crate::ids::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn now() -> chrono::DateTime<chrono::Utc> {
        let v: serde_json::Value = serde_json::from_str(VECTORS).unwrap();
        crate::license::payload::parse_time(v["now"].as_str().unwrap()).unwrap()
    }

    fn licensed(tag: &str) -> (PathBuf, LicenseState) {
        let v: serde_json::Value = serde_json::from_str(VECTORS).unwrap();
        let key = v["vectors"].as_array().unwrap().iter().find(|x| x["name"] == "valid").unwrap()["key"]
            .as_str()
            .unwrap()
            .to_string();
        let dir = temp_dir(tag);
        save_key(&dir, &key).unwrap();
        let state = LicenseState::new(check_startup(&dir, Ok(MACHINE.to_string()), now()));
        assert!(state.is_active());
        (dir, state)
    }

    fn revoked_report() -> SyncReport {
        SyncReport { ran: true, license_revoked: true, ..SyncReport::default() }
    }

    #[test]
    fn an_ordinary_report_changes_nothing() {
        let (dir, state) = licensed("ordinary");
        assert!(!lock_if_revoked(&SyncReport { ran: true, pushed: 3, ..SyncReport::default() }, &state, &dir));
        assert!(state.is_active());
        assert!(!crate::license::revoked::revoked_path(&dir).exists());
    }

    #[test]
    fn a_revocation_locks_now_and_after_a_restart() {
        let (dir, state) = licensed("locks");
        let id = active_license_id(&state).expect("an active key has an id");
        assert!(lock_if_revoked(&revoked_report(), &state, &dir));
        assert_eq!(state.status(), LicenseStatus::Locked("revoked".to_string()));
        assert!(crate::license::revoked::is_revoked(&dir, &id));
        // The app is closed and opened again: the same key file, still locked.
        let restarted = check_startup(&dir, Ok(MACHINE.to_string()), now());
        assert_eq!(restarted, LicenseStatus::Locked("revoked".to_string()));
    }

    #[test]
    fn the_license_id_is_only_offered_while_the_key_is_active() {
        let (dir, state) = licensed("id");
        assert!(active_license_id(&state).is_some());
        state.set(LicenseStatus::Locked("expired".into()));
        assert_eq!(active_license_id(&state), None);
        state.set(LicenseStatus::NoKey);
        assert_eq!(active_license_id(&state), None);
        // A revocation report with no active key locks anyway and writes no marker (there is no id to write).
        assert!(lock_if_revoked(&revoked_report(), &state, &dir));
        assert_eq!(state.status().lock_code(), Some("revoked"));
        assert!(!crate::license::revoked::revoked_path(&dir).exists());
    }

    #[test]
    fn the_flag_is_not_part_of_what_the_screen_receives() {
        let json = serde_json::to_value(revoked_report()).unwrap();
        assert!(json.get("license_revoked").is_none(), "{json}");
        assert_eq!(json["ran"], true);
    }
}

#[cfg(test)]
mod license_gate_tests {
    /// P4-33. The loop needs a running app, so (like the command audit in `commands/mod.rs`) this reads
    /// the source: inside `start_background`, the license check must come before the cycle is run.
    #[test]
    fn the_background_loop_checks_the_license_before_every_cycle() {
        let source = include_str!("manager.rs");
        let start = source.find("pub fn start_background").expect("start_background exists");
        let end = source[start..].find("pub(crate) fn log_line").expect("log_line follows") + start;
        let body = &source[start..end];
        let gate = body.find("LicenseState>().is_active()").expect("the loop asks the license state");
        let run = body.find("run_once_checking(&db").expect("the loop runs a cycle");
        assert!(gate < run, "the license must be checked before the cycle runs");
        // It must only skip the tick (keep looping), never end the loop: activation resumes sync.
        let after_gate = &body[gate..run];
        assert!(after_gate.contains("continue;"), "a locked tick is skipped with `continue`");
        assert!(!after_gate.contains("break") && !after_gate.contains("return"), "a locked tick must not end the loop");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::migrations;
    use crate::sync::credentials::MemoryPasswordStore;
    use rusqlite::Connection;

    fn db() -> Db {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        migrations::run(&conn).unwrap();
        settings_service::ensure_device_id(&conn).unwrap();
        settings_service::ensure_restaurant_id(&conn).unwrap();
        Db(std::sync::Mutex::new(conn))
    }

    /// `CYCLE_RUNNING` is process-wide; tests that touch it run one at a time.
    static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn serial() -> std::sync::MutexGuard<'static, ()> {
        SERIAL.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn nowhere() -> std::path::PathBuf {
        std::env::temp_dir().join("natra-no-such-app-data-folder")
    }

    #[tokio::test]
    async fn run_once_is_a_no_op_when_sync_disabled() {
        let _serial = serial();
        let db = db();
        let store = MemoryPasswordStore::default();
        let report = run_once(&db, &store, &nowhere()).await.unwrap();
        assert!(!report.ran);
        assert!(report.error.is_none());
        assert_eq!((report.pushed, report.rejected, report.pulled), (0, 0, 0));
    }

    #[tokio::test]
    async fn run_once_explains_when_sync_is_on_but_no_connection_is_saved() {
        let _serial = serial();
        let db = db();
        {
            let conn = db.lock();
            settings_service::enable_sync(&conn).unwrap();
        }
        let store = MemoryPasswordStore::default();
        let report = run_once(&db, &store, &nowhere()).await.unwrap();
        assert!(report.ran);
        assert_eq!((report.pushed, report.pulled), (0, 0));
        assert!(report.error.as_deref().unwrap().contains("Settings > Sync"), "{:?}", report.error);
        assert_eq!(report.stop_code, None);
    }

    #[test]
    fn failed_report_carries_the_message_and_stops_only_for_permanent_refusals() {
        let transient = SyncReport::failed(&AppError::Sync("could not connect to host:5432: timed out".into()));
        assert!(transient.ran);
        assert!(transient.error.as_deref().unwrap().contains("timed out"));
        assert_eq!(transient.stop_code, None);

        let permanent = SyncReport::failed(&AppError::Sync("batch_too_large: too many entries".into()));
        assert_eq!(permanent.stop_code.as_deref(), Some("batch_too_large"));
    }

    #[test]
    fn only_one_cycle_at_a_time_and_the_flag_is_released() {
        let _serial = serial();
        // Both checks in one test: the flag is process-wide, parallel tests must not race on it.
        let first = CycleGuard::try_acquire().expect("free at first");
        assert!(CycleGuard::try_acquire().is_none(), "a second cycle must not start");
        drop(first);
        let again = CycleGuard::try_acquire();
        assert!(again.is_some(), "released on drop");
    }

    #[tokio::test]
    async fn a_second_caller_gets_a_busy_report_and_does_nothing() {
        let _serial = serial();
        let db = db();
        let store = MemoryPasswordStore::default();
        let report = {
            let _running = CycleGuard::try_acquire().expect("free: tests are serialized");
            run_once(&db, &store, &nowhere()).await.unwrap()
        };
        assert!(report.busy);
        assert!(!report.ran);
        assert_eq!(log_line(&report), None, "a skipped cycle is not logged");
    }

    #[test]
    fn log_lines_say_what_happened_and_stay_silent_otherwise() {
        assert_eq!(log_line(&SyncReport::disabled()), None);
        let ok = SyncReport { ran: true, pushed: 3, rejected: 1, pulled: 2, ..SyncReport::default() };
        assert_eq!(log_line(&ok).unwrap(), "[sync] pushed 3 rejected 1 pulled 2");
        let bad = SyncReport::failed(&AppError::Sync("timed out".into()));
        assert!(log_line(&bad).unwrap().starts_with("[sync] cycle failed:"));
    }

    #[test]
    fn the_loop_backs_off_after_failures_and_recovers_after_success() {
        let mut state = RetryState::new();
        let t0 = Duration::from_secs(100);
        let failed = SyncReport::failed(&AppError::Sync("no network".into()));
        after_cycle(&mut state, &failed, t0, 0.5);
        assert_eq!(state.failures(), 1);
        assert!(!state.is_due(t0 + Duration::from_secs(1)), "waits after a failure");
        assert!(state.is_due(t0 + Duration::from_secs(10)), "5 s base, at most +20%");
        after_cycle(&mut state, &failed, t0, 0.5);
        assert_eq!(state.failures(), 2);

        let ok = SyncReport { ran: true, pushed: 1, ..SyncReport::default() };
        after_cycle(&mut state, &ok, t0, 0.5);
        assert_eq!(state.failures(), 0);
        assert!(state.is_due(t0));
    }

    #[test]
    fn rejections_with_nothing_accepted_count_as_a_failed_cycle() {
        let mut state = RetryState::new();
        let only_rejected = SyncReport { ran: true, rejected: 2, ..SyncReport::default() };
        after_cycle(&mut state, &only_rejected, Duration::ZERO, 0.5);
        assert_eq!(state.failures(), 1);
        let mixed = SyncReport { ran: true, rejected: 1, pushed: 4, ..SyncReport::default() };
        after_cycle(&mut state, &mixed, Duration::ZERO, 0.5);
        assert_eq!(state.failures(), 0);
    }

    #[test]
    fn a_permanent_refusal_stops_the_loop_and_a_skipped_cycle_changes_nothing() {
        let mut state = RetryState::new();
        after_cycle(&mut state, &SyncReport::busy(), Duration::ZERO, 0.5);
        after_cycle(&mut state, &SyncReport::disabled(), Duration::ZERO, 0.5);
        assert_eq!(state.failures(), 0);

        let refused = SyncReport::failed(&AppError::Sync("device_belongs_to_other_restaurant: no".into()));
        after_cycle(&mut state, &refused, Duration::ZERO, 0.5);
        assert_eq!(state.stopped_by(), Some("device_belongs_to_other_restaurant"));
        assert!(!state.is_due(Duration::from_secs(100_000)));
    }

    #[tokio::test]
    async fn the_report_carries_the_backlog_even_when_the_cycle_fails() {
        use crate::sync::queue::{self, Operation};
        let _serial = serial();
        let db = db();
        {
            let conn = db.lock();
            settings_service::enable_sync(&conn).unwrap();
            for i in 0..3 {
                let id = crate::ids::new_id();
                queue::enqueue(&conn, "waiters", &id, Operation::Insert, Some(&serde_json::json!({ "id": id, "n": i }))).unwrap();
            }
            let first = queue::pending(&conn, 1).unwrap()[0].id;
            queue::park(&conn, first).unwrap();
        }
        let store = MemoryPasswordStore::default();
        let report = run_once(&db, &store, &nowhere()).await.unwrap();
        assert!(report.ran && report.error.is_some(), "no connection is saved, so the cycle fails");
        assert_eq!((report.pending, report.failed), (2, 1));
    }

    #[tokio::test]
    async fn a_disabled_or_busy_report_has_no_backlog_numbers() {
        let _serial = serial();
        let db = db();
        let store = MemoryPasswordStore::default();
        let off = run_once(&db, &store, &nowhere()).await.unwrap();
        assert_eq!((off.ran, off.pending, off.failed), (false, 0, 0));
    }

    #[test]
    fn the_report_serializes_with_the_fields_the_screen_reads() {
        let report = SyncReport { ran: true, pushed: 3, rejected: 1, pulled: 2, pending: 4, failed: 1, ..SyncReport::default() };
        let json = serde_json::to_value(&report).unwrap();
        for key in ["ran", "pushed", "rejected", "pulled", "error", "stop_code", "busy", "pending", "failed"] {
            assert!(json.get(key).is_some(), "missing {key}");
        }
        assert_eq!(json["pushed"], 3);
        assert_eq!(json["pending"], 4);
        assert!(json["error"].is_null());
    }

    #[test]
    fn offline_wording_is_told_apart_from_real_errors() {
        for offline in [
            "could not connect to db.example:5432: connection refused",
            "could not connect to db.example:5432: no answer within 15 s (is the internet connection down?)",
            "push timed out after 60 s; the network may be down or too slow",
        ] {
            assert!(looks_offline(offline), "{offline}");
        }
        for real in [
            "could not connect to db.example:5432: password authentication failed for user \"u\"",
            "could not connect to db.example:5432: invalid peer certificate",
            "could not connect to db.example:5432: the user name or password was refused (x)",
            "could not connect to db.example:5432: the database name does not exist on that server (x)",
            "could not connect to db.example:5432: the TLS handshake failed; the server may not offer TLS on this port (x)",
            "The cloud database is at version 20 but this app needs version 25.",
            "device_belongs_to_other_restaurant: not yours",
            "server error: canceling statement",
            "",
        ] {
            assert!(!looks_offline(real), "{real}");
        }
    }

    #[test]
    fn last_cycle_copies_the_report_and_marks_offline_only_without_a_stop_code() {
        let mut r = SyncReport { ran: true, pushed: 3, pulled: 2, rejected: 1, pending: 4, failed: 5, ..SyncReport::default() };
        let ok = LastCycle::from_report(&r, 1_700_000_000);
        assert_eq!((ok.at_unix, ok.pushed, ok.pulled, ok.rejected, ok.pending, ok.failed), (1_700_000_000, 3, 2, 1, 4, 5));
        assert!(ok.error.is_none() && !ok.offline);

        r.error = Some("could not connect to h:1: timed out".into());
        assert!(LastCycle::from_report(&r, 1).offline);

        r.stop_code = Some("device_belongs_to_other_restaurant".into());
        let stopped = LastCycle::from_report(&r, 1);
        assert!(!stopped.offline, "a setup refusal is an error, not offline");
        assert_eq!(stopped.stop_code.as_deref(), Some("device_belongs_to_other_restaurant"));
    }

    #[test]
    fn status_follows_the_switch_and_the_running_flag() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let db = db();
        let off = status(&db).unwrap();
        assert!(!off.enabled && !off.running);

        settings_service::enable_sync(&db.lock()).unwrap();
        assert!(status(&db).unwrap().enabled);

        let guard = CycleGuard::try_acquire().expect("flag free");
        assert!(status(&db).unwrap().running);
        drop(guard);
        assert!(!status(&db).unwrap().running);

        record_cycle(&SyncReport { ran: true, pushed: 1, ..SyncReport::default() });
        let last = status(&db).unwrap().last.expect("recorded");
        assert_eq!(last.pushed, 1);
        assert!(last.at_unix > 1_600_000_000);
    }

    #[test]
    fn status_carries_the_storage_answer_only_while_sync_is_on() {
        use super::super::storage_monitor::{self, StorageLevel, StorageStatus};
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let db = db();
        storage_monitor::set_latest_for_test(Some(StorageStatus {
            level: StorageLevel::Warning,
            used_bytes: 1_600_000_000,
            limit_bytes: 2_147_483_648,
            percent: 74,
            change_log_bytes: 400_000_000,
            checked_at_unix: 1_800_000_000,
        }));

        assert_eq!(status(&db).unwrap().storage, None, "sync is off: nothing about the cloud is shown");
        settings_service::enable_sync(&db.lock()).unwrap();
        let on = status(&db).unwrap();
        assert_eq!(on.storage.as_ref().map(|s| (s.level, s.percent)), Some((StorageLevel::Warning, 74)));
        let json = serde_json::to_value(&on).unwrap();
        assert_eq!(json["storage"]["level"], "warning");
        assert_eq!(json["storage"]["percent"], 74);

        storage_monitor::set_latest_for_test(None);
        assert_eq!(status(&db).unwrap().storage, None, "no check has worked yet");
        assert!(serde_json::to_value(status(&db).unwrap()).unwrap()["storage"].is_null());
    }

    #[test]
    fn error_kinds_tell_the_person_what_to_do() {
        let cases: &[(&str, &str)] = &[
            ("could not connect to db:5432: the user name or password was refused (server error: password authentication failed for user \"u\")", "credentials"),
            ("could not connect to db:5432: password authentication failed for user \"u\"", "credentials"),
            ("could not connect to db:5432: the server certificate is not signed by the imported CA, does not match the host name, or is out of date (invalid peer certificate: UnknownIssuer)", "certificate"),
            ("table recipes is not synced (update the app?)", "app_update"),
            ("The cloud database is at version 20 but this app needs version 25. Ask your administrator to apply the missing postgres/*.sql files.", "database_update"),
            ("The NATRA database setup is not installed in this database.", "database_update"),
            ("the NATRA functions are missing or this account may not call them; the database setup (postgres/*.sql) may not be applied", "database_update"),
            ("could not connect to db:5432: nothing is accepting connections at that host and port (connection refused)", "offline"),
            ("could not connect to db:5432: no answer within 15 s (is the internet connection down?)", "offline"),
            ("push timed out after 60 s; the network may be down or too slow", "offline"),
            ("could not connect to db:5432: the database name does not exist on that server (server error: database \"x\" does not exist)", "database_name"),
            ("could not connect to db:5432: the TLS handshake failed; the server may not offer TLS on this port (handshake failure)", "tls"),
            ("could not connect to db:5432: the host name could not be found; check the spelling and the internet connection (failed to lookup address information)", "offline"),
            ("this database account may not call the NATRA functions", "permission"),
            ("server error: canceling statement due to statement timeout", "other"),
            ("disk full: this computer has no free space left, so this action was not saved.", "disk_full"),
            ("database busy: the data file is in use by another program.", "database_busy"),
        ];
        for (text, want) in cases {
            assert_eq!(error_kind(text, None), *want, "{text}");
        }
        // A refusal the server will repeat is never "offline", even with connection-like words.
        assert_eq!(error_kind("could not connect to h:1: timed out", Some("device_belongs_to_other_restaurant")), "other");
    }

    /// The sentences the person sees come from `postgres::hint_for` / `explain_connect_error`.
    /// If someone rewords one of them, this test fails instead of the kind silently turning
    /// into "other" (P5-08). Raw driver texts -> real hint -> the kind the screen relies on.
    #[test]
    fn real_connect_failures_get_the_kind_the_screen_expects() {
        let cases: &[(&str, &str)] = &[
            ("error connecting to server: failed to lookup address information: Name or service not known", "offline"),
            ("error connecting to server: Connection refused (os error 111)", "offline"),
            ("error connecting to server: connection timed out", "offline"),
            ("error performing TLS handshake: received fatal alert: HandshakeFailure", "tls"),
            ("error performing TLS handshake: invalid peer certificate: UnknownIssuer", "certificate"),
            ("error performing TLS handshake: invalid peer certificate: NotValidForName", "certificate"),
            ("error performing TLS handshake: invalid peer certificate: Expired", "certificate"),
        ];
        for (raw, want) in cases {
            let hint = crate::sync::postgres::hint_for(raw).unwrap_or_else(|| panic!("no hint for {raw}"));
            let shown = format!("could not connect to db.example:5432: {hint} ({raw})");
            assert_eq!(error_kind(&shown, None), *want, "{shown}");
        }
        // Server error codes are mapped in `explain_connect_error`; their fixed sentences:
        let refused = "could not connect to db.example:5432: the user name or password was refused (x)";
        let no_db = "could not connect to db.example:5432: the database name does not exist on that server (x)";
        assert_eq!(error_kind(refused, None), "credentials");
        assert_eq!(error_kind(no_db, None), "database_name");
        // Schema mismatch sentence from connection_test, both directions.
        let old = crate::sync::connection_test::schema_problem(20).expect("old database is a problem");
        assert_eq!(error_kind(&old, None), "database_update");
        let none = crate::sync::connection_test::schema_problem(0).expect("no setup is a problem");
        assert_eq!(error_kind(&none, None), "database_update");
        assert!(crate::sync::connection_test::schema_problem(i32::MAX).is_none());
        // Missing functions / missing grants (explain_query_error).
        assert_eq!(
            error_kind("the NATRA functions are missing or this account may not call them; the database setup (postgres/*.sql) may not be applied", None),
            "database_update"
        );
        assert_eq!(error_kind("this database account may not call the NATRA functions", None), "permission");
    }

    #[test]
    fn last_cycle_carries_the_kind_only_for_failed_cycles() {
        let mut r = SyncReport { ran: true, ..SyncReport::default() };
        assert_eq!(LastCycle::from_report(&r, 1).kind, None);
        r.error = Some("could not connect to h:1: the user name or password was refused (x)".into());
        let c = LastCycle::from_report(&r, 1);
        assert_eq!(c.kind, Some("credentials"));
        assert!(!c.offline, "a refused password is not offline");
        r.error = Some("could not connect to h:1: connection refused".into());
        let c = LastCycle::from_report(&r, 1);
        assert_eq!((c.kind, c.offline), (Some("offline"), true));
    }
}
