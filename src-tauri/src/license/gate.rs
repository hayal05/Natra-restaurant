//! Where the license is enforced while the app runs (P4-13, P4-14).
//!
//! The startup verdict (`state.rs`) is only a cache. A single `is_licensed()` that everything trusts would be
//! one obvious thing to patch, so the license is also re-verified from the files at other points, and each
//! point uses a DIFFERENT code path:
//!
//! - **login** (`recheck_at_login`): the full chain again through `LicenseState::refresh` (steps 1 to 8,
//!   records the clock, replaces the cache). Recovers from a transient problem and catches a changed file.
//! - **checkout** (`recheck_at_checkout`): does not look at the cache at all. It loads the key file itself and
//!   runs steps 1 to 7 plus a READ-ONLY clock comparison (nothing is written on the hot path). If the file no
//!   longer verifies, the cache is locked too, so every other command stops with it.
//!
//! Both fail closed and return the same error texts the activation screen looks for (`LICENSE_REQUIRED`,
//! `LICENSE_LOCKED_PREFIX`); do not reword them without changing `src/js`.

use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};

use super::clock::{evaluate, read_last_seen, ClockError};
use super::keys::verify_for_machine_at;
use super::revoked::is_revoked;
use super::state::{LicenseState, LicenseStatus, CODE_DAMAGED, CODE_MACHINE_ID, CODE_REVOKED};
use super::store::load_key;
use crate::errors::{AppError, AppResult};

/// Error text when no key is stored (the activation screen is what the person needs).
pub const LICENSE_REQUIRED: &str = "license required";
/// Error text when a key exists but is not accepted; the stable code follows it, e.g. `license locked: expired`.
pub const LICENSE_LOCKED_PREFIX: &str = "license locked: ";

/// Managed state: where the license files live (`<app_data>`). Commands that re-verify take it next to
/// `LicenseState`.
#[derive(Debug, Clone)]
pub struct LicenseDir(pub PathBuf);

/// Turn a verdict into the command result: `Ok` only for `Active`.
pub fn ensure_active(status: &LicenseStatus) -> AppResult<()> {
    match status {
        LicenseStatus::Active(_) => Ok(()),
        LicenseStatus::NoKey => Err(AppError::Auth(LICENSE_REQUIRED.to_string())),
        LicenseStatus::Locked(code) => {
            Err(AppError::Auth(format!("{LICENSE_LOCKED_PREFIX}{code}")))
        }
    }
}

/// The gate every command goes through (P4-14), first line of the command, before `require_session`: `Ok`
/// only when the cached verdict is `Active`. The cache is set at startup (`state.rs`) and kept honest by the
/// re-checks below and by `activate`. Only the activation commands are exempt (see the audit in
/// `commands/mod.rs`); `login` and `checkout` use the stronger `recheck_*` instead.
pub fn require_license(state: &LicenseState) -> AppResult<()> {
    ensure_active(&state.status())
}

/// Re-verification point 1, at login: the whole check again, cache replaced with the result.
pub fn recheck_at_login(
    state: &LicenseState,
    app_data_dir: &Path,
    machine: Result<String, String>,
    now: DateTime<Utc>,
) -> AppResult<()> {
    let status = state.refresh(app_data_dir, machine, now);
    ensure_active(&status)
}

/// What the checkout re-check found, without touching any state.
fn verdict_from_files(
    app_data_dir: &Path,
    machine: Result<String, String>,
    now: DateTime<Utc>,
) -> LicenseStatus {
    let key = match load_key(app_data_dir) {
        Ok(Some(key)) => key,
        Ok(None) => return LicenseStatus::NoKey,
        Err(_) => return LicenseStatus::Locked(CODE_DAMAGED.to_string()),
    };
    let machine = match machine {
        Ok(code) => code,
        Err(_) => return LicenseStatus::Locked(CODE_MACHINE_ID.to_string()),
    };
    let payload = match verify_for_machine_at(&key, &machine, now) {
        Ok(payload) => payload,
        Err(e) => return LicenseStatus::Locked(e.code().to_string()),
    };
    // Step 8 without writing: the record is read and compared, never updated here.
    let clock = read_last_seen(app_data_dir, &machine).and_then(|last| evaluate(last, now));
    match clock {
        Ok(_) if is_revoked(app_data_dir, &payload.id) => LicenseStatus::Locked(CODE_REVOKED.to_string()),
        Ok(_) => LicenseStatus::Active(payload),
        Err(ClockError::RolledBack) => LicenseStatus::Locked("clock_rolled_back".to_string()),
        Err(ClockError::Storage(_)) => LicenseStatus::Locked("storage".to_string()),
    }
}

/// Re-verification point 2, at checkout: straight from the files, independent of the cache. A key that no
/// longer verifies locks the cache as well and refuses the sale.
pub fn recheck_at_checkout(
    state: &LicenseState,
    app_data_dir: &Path,
    machine: Result<String, String>,
    now: DateTime<Utc>,
) -> AppResult<()> {
    let status = verdict_from_files(app_data_dir, machine, now);
    if !status.is_active() {
        state.set(status.clone());
        return ensure_active(&status);
    }
    // The files are fine, but a locked cache (set by another check) still refuses; only login raises it.
    ensure_active(&state.status())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::license::state::check_startup;
    use crate::license::store::{license_path, save_key};
    use chrono::Duration;
    use serde_json::Value;
    use std::fs;

    const VECTORS: &str = include_str!("../../../tests/license_vectors.json");
    const MACHINE: &str = "7K2M-9QXD-4TPA-H3WZ";

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("natra-gate-{}-{}", tag, crate::ids::new_id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn vectors() -> Value {
        serde_json::from_str(VECTORS).unwrap()
    }

    fn vector(name: &str) -> String {
        vectors()["vectors"]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["name"] == name)
            .unwrap()["key"]
            .as_str()
            .unwrap()
            .to_string()
    }

    fn now() -> DateTime<Utc> {
        crate::license::payload::parse_time(vectors()["now"].as_str().unwrap()).unwrap()
    }

    fn machine() -> Result<String, String> {
        Ok(MACHINE.to_string())
    }

    /// A licensed app: valid key stored, startup check done, cache Active.
    fn licensed(tag: &str) -> (PathBuf, LicenseState) {
        let dir = temp_dir(tag);
        save_key(&dir, &vector("valid")).unwrap();
        let state = LicenseState::new(check_startup(&dir, machine(), now()));
        assert!(state.is_active());
        (dir, state)
    }

    fn text(result: AppResult<()>) -> String {
        result.unwrap_err().to_string()
    }

    #[test]
    fn ensure_active_maps_the_three_verdicts() {
        assert!(ensure_active(&LicenseStatus::NoKey).is_err());
        assert_eq!(
            text(ensure_active(&LicenseStatus::NoKey)),
            format!("authentication error: {LICENSE_REQUIRED}")
        );
        assert_eq!(
            text(ensure_active(&LicenseStatus::Locked("expired".into()))),
            "authentication error: license locked: expired"
        );
    }

    #[test]
    fn require_license_follows_the_cached_verdict() {
        let state = LicenseState::new(LicenseStatus::NoKey);
        assert_eq!(text(require_license(&state)), format!("authentication error: {LICENSE_REQUIRED}"));
        state.set(LicenseStatus::Locked("bad_signature".into()));
        assert_eq!(
            text(require_license(&state)),
            "authentication error: license locked: bad_signature"
        );
        let (_dir, active) = licensed("require-ok");
        assert!(require_license(&active).is_ok());
    }

    #[test]
    fn login_passes_with_a_good_key() {
        let (dir, state) = licensed("login-ok");
        assert!(recheck_at_login(&state, &dir, machine(), now()).is_ok());
        assert!(state.is_active());
    }

    #[test]
    fn login_catches_a_file_tampered_after_startup_and_locks_the_cache() {
        let (dir, state) = licensed("login-tamper");
        fs::write(license_path(&dir), vector("tampered")).unwrap();
        // The cache still says Active until a re-check looks at the file.
        assert!(state.is_active());
        let err = text(recheck_at_login(&state, &dir, machine(), now()));
        assert_eq!(err, "authentication error: license locked: bad_signature");
        assert!(!state.is_active());
    }

    #[test]
    fn login_with_the_key_removed_asks_for_activation() {
        let (dir, state) = licensed("login-removed");
        fs::remove_file(license_path(&dir)).unwrap();
        let err = text(recheck_at_login(&state, &dir, machine(), now()));
        assert_eq!(err, format!("authentication error: {LICENSE_REQUIRED}"));
        assert_eq!(state.status(), LicenseStatus::NoKey);
    }

    #[test]
    fn login_recovers_when_a_valid_key_is_back() {
        let dir = temp_dir("login-recover");
        let state = LicenseState::new(LicenseStatus::Locked("storage".into()));
        save_key(&dir, &vector("valid")).unwrap();
        assert!(recheck_at_login(&state, &dir, machine(), now()).is_ok());
        assert!(state.is_active());
    }

    #[test]
    fn login_catches_a_clock_set_back() {
        let (dir, state) = licensed("login-clock");
        let err = text(recheck_at_login(&state, &dir, machine(), now() - Duration::days(1)));
        assert_eq!(err, "authentication error: license locked: clock_rolled_back");
    }

    fn licensed_id(state: &LicenseState) -> String {
        match state.status() {
            LicenseStatus::Active(p) => p.id,
            other => panic!("expected Active, got {other:?}"),
        }
    }

    #[test]
    fn checkout_and_login_catch_a_license_revoked_online() {
        // P4-32: both re-verification points read the marker from the files, whatever the cache says.
        let (dir, state) = licensed("revoked-checkout");
        crate::license::revoked::mark_revoked(&dir, &licensed_id(&state)).unwrap();
        assert!(state.is_active()); // stale cache
        let err = text(recheck_at_checkout(&state, &dir, machine(), now()));
        assert_eq!(err, "authentication error: license locked: revoked");
        assert!(!state.is_active());

        let (dir, state) = licensed("revoked-login");
        crate::license::revoked::mark_revoked(&dir, &licensed_id(&state)).unwrap();
        let err = text(recheck_at_login(&state, &dir, machine(), now()));
        assert_eq!(err, "authentication error: license locked: revoked");
        assert!(!state.is_active());
    }

    #[test]
    fn checkout_passes_with_a_good_key_and_writes_nothing() {
        let (dir, state) = licensed("checkout-ok");
        let clock_file = dir.join(crate::license::clock::CLOCK_FILE);
        let before = fs::read_to_string(&clock_file).unwrap();
        // Hours later: the read-only check must not move the record.
        assert!(recheck_at_checkout(&state, &dir, machine(), now() + Duration::hours(5)).is_ok());
        assert_eq!(fs::read_to_string(&clock_file).unwrap(), before);
        assert!(state.is_active());
    }

    #[test]
    fn checkout_does_not_trust_the_cache() {
        let (dir, state) = licensed("checkout-cache");
        fs::remove_file(license_path(&dir)).unwrap();
        assert!(state.is_active()); // stale cache
        let err = text(recheck_at_checkout(&state, &dir, machine(), now()));
        assert_eq!(err, format!("authentication error: {LICENSE_REQUIRED}"));
        // ...and the failed re-check locks everything else too.
        assert!(!state.is_active());
    }

    #[test]
    fn checkout_catches_tampering_wrong_machine_and_damage() {
        let (dir, state) = licensed("checkout-tamper");
        fs::write(license_path(&dir), vector("tampered")).unwrap();
        assert_eq!(
            text(recheck_at_checkout(&state, &dir, machine(), now())),
            "authentication error: license locked: bad_signature"
        );

        let (dir, state) = licensed("checkout-machine");
        assert_eq!(
            text(recheck_at_checkout(&state, &dir, Ok("AAAA-BBBB-CCCC-DDDD".into()), now())),
            "authentication error: license locked: wrong_machine"
        );

        let (dir, state) = licensed("checkout-damaged");
        fs::write(license_path(&dir), vec![b'a'; 100_000]).unwrap();
        assert_eq!(
            text(recheck_at_checkout(&state, &dir, machine(), now())),
            "authentication error: license locked: damaged"
        );

        let (dir, state) = licensed("checkout-no-machine");
        assert_eq!(
            text(recheck_at_checkout(&state, &dir, Err("none".into()), now())),
            "authentication error: license locked: machine_id"
        );
    }

    #[test]
    fn checkout_catches_a_clock_set_back_and_a_forged_clock_record() {
        let (dir, state) = licensed("checkout-clock");
        assert_eq!(
            text(recheck_at_checkout(&state, &dir, machine(), now() - Duration::days(1))),
            "authentication error: license locked: clock_rolled_back"
        );

        let (dir, state) = licensed("checkout-forged");
        fs::write(dir.join(crate::license::clock::CLOCK_FILE), "123.deadbeef").unwrap();
        assert_eq!(
            text(recheck_at_checkout(&state, &dir, machine(), now())),
            "authentication error: license locked: clock_rolled_back"
        );
    }

    #[test]
    fn checkout_refuses_while_the_cache_is_locked_and_never_unlocks_it() {
        // Only login (full refresh) may bring the cache back; checkout never raises it.
        let (dir, state) = licensed("checkout-no-raise");
        state.set(LicenseStatus::Locked("expired".into()));
        assert_eq!(
            text(recheck_at_checkout(&state, &dir, machine(), now())),
            "authentication error: license locked: expired"
        );
        assert!(!state.is_active());
    }
}
