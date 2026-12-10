//! Optional online revocation check (P4-32; docs/OFFLINE_SYNC_PLAN.md section 14, server side
//! `postgres/025_license_status.sql`).
//!
//! The signed key on this computer is what proves a license, and it works with no network. The cloud
//! can additionally KNOW that a license was revoked (a refund, a stolen key). Once in a while, right
//! after a clean sync cycle (the connection is known to work), the app asks `license_status(<its
//! license id>)`. Only one answer changes anything:
//!
//! - `revoked`: the manager locks the app (`LicenseState` -> `Locked("revoked")`) and writes the
//!   marker `license/revoked.rs`, so the lock survives a restart. A new key (new license id) unlocks.
//! - `active`, `expired`, `unknown`: nothing. Expiry is judged from the signed key; an unknown id
//!   (a key issued by hand) must never lock a restaurant.
//! - any error, a timeout, an old database without 025, an answer that does not add up: nothing,
//!   one log line, and the next try is an hour later. Offline-first: silence never locks.
//!
//! It never fails a sync cycle and never touches its report. Scheduling: at most once an hour (also
//! after a failure), immediately when the license id differs from the last one asked about (a new
//! key was activated), and immediately when the clock went backwards. The decision is a pure
//! function of the stored schedule, the id and the time passed in, so tests need no clock.
//! Only a device that is online and syncing can learn of a revocation; one that never syncs keeps
//! working until its own key expires, which is the offline-first trade-off the plan accepts.

use std::sync::Mutex;

use super::transport::{LicenseStanding, SyncTransport};

/// Between two checks, after a success and after a failure alike.
pub const CHECK_EVERY_SECS: i64 = 60 * 60;

/// What the check found. The caller acts only on `Revoked`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Not asked this time (asked less than an hour ago).
    Skipped,
    /// Asked: nothing to do (not revoked, or no usable answer).
    Fine,
    /// The cloud says this license id is revoked.
    Revoked,
}

/// When and about which license id the cloud was last asked.
pub struct Schedule(Mutex<Option<(String, i64)>>);

impl Schedule {
    pub const fn new() -> Self {
        Schedule(Mutex::new(None))
    }

    /// True when a check is due now; then the moment is recorded (so a failing call also waits an hour).
    fn take_turn(&self, license_id: &str, now_unix: i64) -> bool {
        let mut last = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let due = match &*last {
            None => true,
            Some((id, at)) => id != license_id || now_unix < *at || now_unix - *at >= CHECK_EVERY_SECS,
        };
        if due {
            *last = Some((license_id.to_string(), now_unix));
        }
        due
    }
}

static SCHEDULE: Schedule = Schedule::new();

/// Ask the cloud if it is time. Never returns an error: a failed call is logged and counts as `Fine`.
pub(crate) async fn check_at<T: SyncTransport>(
    transport: &T,
    schedule: &Schedule,
    license_id: &str,
    now_unix: i64,
) -> Outcome {
    if !schedule.take_turn(license_id, now_unix) {
        return Outcome::Skipped;
    }
    match transport.license_status(license_id).await {
        Ok(LicenseStanding::Revoked) => Outcome::Revoked,
        Ok(_) => Outcome::Fine,
        Err(e) => {
            eprintln!("[sync] online license check failed (tries again in an hour): {e}");
            Outcome::Fine
        }
    }
}

/// Called by the manager after a clean cycle, with the license id of the ACTIVE key.
pub async fn after_good_cycle<T: SyncTransport>(transport: &T, license_id: &str) -> Outcome {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    check_at(transport, &SCHEDULE, license_id, now).await
}

// ---------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;
    use crate::errors::{AppError, AppResult};
    use crate::sync::transport::{PullPage, PushBatch, PushResponse};
    use std::sync::Mutex as StdMutex;

    const ID: &str = "11111111-2222-4333-8444-555555555555";
    const OTHER: &str = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";

    /// A cloud that answers `license_status` from a script and remembers which ids were asked.
    struct Fake {
        script: StdMutex<Vec<AppResult<LicenseStanding>>>,
        asked: StdMutex<Vec<String>>,
    }

    impl Fake {
        fn new(script: Vec<AppResult<LicenseStanding>>) -> Fake {
            Fake { script: StdMutex::new(script), asked: StdMutex::new(Vec::new()) }
        }
        fn asked(&self) -> Vec<String> {
            self.asked.lock().unwrap().clone()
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
        async fn license_status(&self, license_id: &str) -> AppResult<LicenseStanding> {
            self.asked.lock().unwrap().push(license_id.to_string());
            let mut script = self.script.lock().unwrap();
            if script.is_empty() { Ok(LicenseStanding::Active) } else { script.remove(0) }
        }
    }

    /// What every other fake in the project is: it does not override the method.
    struct Plain;
    impl SyncTransport for Plain {
        async fn push(&self, _b: &PushBatch) -> AppResult<PushResponse> { Err(AppError::Internal("unused".into())) }
        async fn pull(&self, _s: i64, _l: u32, _o: bool) -> AppResult<PullPage> { Err(AppError::Internal("unused".into())) }
        async fn schema_version(&self) -> AppResult<i32> { Err(AppError::Internal("unused".into())) }
    }

    fn run<F: std::future::Future>(f: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(f)
    }

    #[test]
    fn the_period_is_one_hour() {
        assert_eq!(CHECK_EVERY_SECS, 3_600);
    }

    #[test]
    fn a_revoked_answer_is_the_only_one_that_says_revoked() {
        for (answer, expected) in [
            (LicenseStanding::Revoked, Outcome::Revoked),
            (LicenseStanding::Active, Outcome::Fine),
            (LicenseStanding::Expired, Outcome::Fine),
            (LicenseStanding::Unknown, Outcome::Fine),
        ] {
            let fake = Fake::new(vec![Ok(answer)]);
            assert_eq!(run(check_at(&fake, &Schedule::new(), ID, 1_000)), expected, "{answer:?}");
        }
    }

    #[test]
    fn every_failure_is_silence_never_a_lock() {
        for err in [
            AppError::Sync("could not connect to the cloud database: timed out".into()),
            AppError::Sync("the call to the cloud database timed out".into()),
            AppError::Sync("function license_status(uuid) does not exist".into()),
            AppError::Sync("unexpected answer to license_status: status revoked without the revoked flag".into()),
            AppError::Internal("anything".into()),
        ] {
            let fake = Fake::new(vec![Err(err)]);
            assert_eq!(run(check_at(&fake, &Schedule::new(), ID, 1_000)), Outcome::Fine);
        }
        // A transport that cannot check at all (the default body) is the same.
        assert_eq!(run(check_at(&Plain, &Schedule::new(), ID, 1_000)), Outcome::Fine);
    }

    #[test]
    fn it_asks_at_most_once_an_hour_and_a_failure_waits_too() {
        let schedule = Schedule::new();
        let fake = Fake::new(vec![Err(AppError::Sync("boom".into()))]);
        assert_eq!(run(check_at(&fake, &schedule, ID, 10_000)), Outcome::Fine); // asked, failed
        assert_eq!(run(check_at(&fake, &schedule, ID, 10_000 + 3_599)), Outcome::Skipped);
        assert_eq!(fake.asked().len(), 1, "the failure did not make it ask again at once");
        assert_eq!(run(check_at(&fake, &schedule, ID, 10_000 + 3_600)), Outcome::Fine);
        assert_eq!(fake.asked().len(), 2);
        assert_eq!(run(check_at(&fake, &schedule, ID, 10_000 + 3_600 + 60)), Outcome::Skipped);
    }

    #[test]
    fn a_new_license_id_is_checked_at_once() {
        let schedule = Schedule::new();
        let fake = Fake::new(vec![Ok(LicenseStanding::Revoked), Ok(LicenseStanding::Active)]);
        assert_eq!(run(check_at(&fake, &schedule, ID, 5_000)), Outcome::Revoked);
        // A new key was activated one minute later: its id has not been asked about yet.
        assert_eq!(run(check_at(&fake, &schedule, OTHER, 5_060)), Outcome::Fine);
        assert_eq!(fake.asked(), vec![ID.to_string(), OTHER.to_string()]);
    }

    #[test]
    fn a_clock_that_went_backwards_does_not_block_the_check_for_hours() {
        let schedule = Schedule::new();
        let fake = Fake::new(vec![]);
        run(check_at(&fake, &schedule, ID, 1_000_000));
        assert_eq!(run(check_at(&fake, &schedule, ID, 1_000_000 - 7_200)), Outcome::Fine);
        assert_eq!(fake.asked().len(), 2);
    }

    #[test]
    fn the_shared_schedule_is_used_by_after_good_cycle() {
        // Not asserting on time: two calls in a row are at most a second apart, so the second one is skipped.
        let fake = Fake::new(vec![Ok(LicenseStanding::Active)]);
        let id = "99999999-2222-4333-8444-555555555555"; // an id no other test uses
        assert_eq!(run(after_good_cycle(&fake, id)), Outcome::Fine);
        assert_eq!(run(after_good_cycle(&fake, id)), Outcome::Skipped);
        assert_eq!(fake.asked(), vec![id.to_string()]);
    }
}
