//! The license verdict the running app keeps (P4-12). At startup the stored key is re-verified from scratch
//! (`store::load_key` -> `clock::verify_full`, steps 1 to 8 of docs/LICENSE_FORMAT.md) and the result is cached
//! in Tauri managed state as `LicenseState`. Nothing is believed just because a file exists: a copied,
//! edited, expired, rolled-back or wrong-computer key ends up `Locked`.
//!
//! Three outcomes (`LicenseStatus`):
//! - `NoKey`: nothing stored (first run, or the file only holds whitespace). The activation screen is shown.
//! - `Active(payload)`: the key passed every step on this computer, now.
//! - `Locked(code)`: a key exists but is not accepted. `code` is the stable spec code (`bad_signature`,
//!   `wrong_machine`, `expired`, `clock_rolled_back`, ...) or one of ours: `damaged` (the file cannot be a
//!   key file), `machine_id` (this computer gave no machine id), `storage` (disk problem while recording the
//!   clock), `state` (the cache itself was poisoned by a panic), `revoked` (the cloud revoked this license id, P4-32).
//!
//! The cache fails closed: if the mutex was poisoned the status reads as `Locked("state")`, never as `Active`.
//! This file only decides and stores the verdict; refusing commands is P4-14 and the second and third
//! re-verification points are P4-13.

use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use chrono::{DateTime, Utc};

use super::clock::verify_full;
use super::payload::Payload;
use super::revoked::is_revoked;
use super::store::load_key;

/// Lock codes that are ours (the others come from `LicenseError::code`).
pub const CODE_DAMAGED: &str = "damaged";
pub const CODE_MACHINE_ID: &str = "machine_id";
pub const CODE_STATE: &str = "state";
/// The cloud revoked this license id (P4-32, `revoked.rs`). A new key has a new id and is not affected.
pub const CODE_REVOKED: &str = "revoked";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LicenseStatus {
    NoKey,
    Active(Payload),
    Locked(String),
}

impl LicenseStatus {
    /// Only a verified key unlocks the app.
    pub fn is_active(&self) -> bool {
        matches!(self, LicenseStatus::Active(_))
    }

    /// Short name for the screen: `no_key`, `active` or `locked`.
    pub fn name(&self) -> &'static str {
        match self {
            LicenseStatus::NoKey => "no_key",
            LicenseStatus::Active(_) => "active",
            LicenseStatus::Locked(_) => "locked",
        }
    }

    /// Why it is locked, `None` for the other two outcomes.
    pub fn lock_code(&self) -> Option<&str> {
        match self {
            LicenseStatus::Locked(code) => Some(code.as_str()),
            _ => None,
        }
    }
}

/// Run the whole check once. `machine` is `machine::machine_code()` (passed in so tests need no real
/// computer id) and `now` is read once by the caller.
///
/// Order: no key file means `NoKey` (the machine code is not needed to show the activation screen); a file
/// that cannot be a key file is `Locked("damaged")`; then the machine id; then `verify_full`.
pub fn check_startup(
    app_data_dir: &Path,
    machine: Result<String, String>,
    now: DateTime<Utc>,
) -> LicenseStatus {
    let key = match load_key(app_data_dir) {
        Ok(None) => return LicenseStatus::NoKey,
        Ok(Some(key)) => key,
        Err(_) => return LicenseStatus::Locked(CODE_DAMAGED.to_string()),
    };
    let machine = match machine {
        Ok(code) => code,
        Err(_) => return LicenseStatus::Locked(CODE_MACHINE_ID.to_string()),
    };
    match verify_full(app_data_dir, &key, &machine, now) {
        Ok(payload) if is_revoked(app_data_dir, &payload.id) => LicenseStatus::Locked(CODE_REVOKED.to_string()),
        Ok(payload) => LicenseStatus::Active(payload),
        Err(e) => LicenseStatus::Locked(e.code().to_string()),
    }
}

/// Managed state: the cached verdict. Registered in `lib.rs` right after the data directory exists.
pub struct LicenseState(Mutex<LicenseStatus>);

impl LicenseState {
    pub fn new(status: LicenseStatus) -> Self {
        LicenseState(Mutex::new(status))
    }

    /// Lock the slot, failing closed: a poisoned mutex is replaced by `Locked("state")`, so a panic in
    /// another thread can never leave a stale `Active` behind.
    fn lock(&self) -> MutexGuard<'_, LicenseStatus> {
        match self.0.lock() {
            Ok(guard) => guard,
            Err(poisoned) => {
                let mut guard = poisoned.into_inner();
                *guard = LicenseStatus::Locked(CODE_STATE.to_string());
                self.0.clear_poison();
                guard
            }
        }
    }

    /// A copy of the cached verdict.
    pub fn status(&self) -> LicenseStatus {
        self.lock().clone()
    }

    pub fn is_active(&self) -> bool {
        self.lock().is_active()
    }

    /// Replace the cached verdict (after activation, or a later re-verification).
    pub fn set(&self, status: LicenseStatus) {
        *self.lock() = status;
    }

    /// Verify again from the files and replace the cached verdict with the new result, which is also returned.
    pub fn refresh(
        &self,
        app_data_dir: &Path,
        machine: Result<String, String>,
        now: DateTime<Utc>,
    ) -> LicenseStatus {
        let status = check_startup(app_data_dir, machine, now);
        self.set(status.clone());
        status
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::license::store::{license_path, save_key};
    use chrono::Duration;
    use serde_json::Value;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::Arc;

    const VECTORS: &str = include_str!("../../../tests/license_vectors.json");
    const MACHINE: &str = "7K2M-9QXD-4TPA-H3WZ";

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("natra-state-{}-{}", tag, crate::ids::new_id()));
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

    fn vector_now() -> DateTime<Utc> {
        crate::license::payload::parse_time(vectors()["now"].as_str().unwrap()).unwrap()
    }

    fn machine() -> Result<String, String> {
        Ok(MACHINE.to_string())
    }

    fn active_id(dir: &PathBuf) -> String {
        match check_startup(dir, machine(), vector_now()) {
            LicenseStatus::Active(p) => p.id,
            other => panic!("expected Active, got {other:?}"),
        }
    }

    #[test]
    fn a_revoked_license_id_locks_the_key_at_every_start() {
        // P4-32: the marker written after an online revocation outlives the process.
        let dir = temp_dir("revoked");
        save_key(&dir, &vector("valid")).unwrap();
        let id = active_id(&dir);
        crate::license::revoked::mark_revoked(&dir, &id).unwrap();
        for _ in 0..2 {
            let status = check_startup(&dir, machine(), vector_now());
            assert_eq!(status, LicenseStatus::Locked(CODE_REVOKED.to_string()));
            assert_eq!(status.lock_code(), Some("revoked"));
        }
    }

    #[test]
    fn another_licenses_revocation_does_not_lock_this_key() {
        let dir = temp_dir("revoked-other");
        save_key(&dir, &vector("valid")).unwrap();
        crate::license::revoked::mark_revoked(&dir, "00000000-0000-4000-8000-000000000001").unwrap();
        assert!(check_startup(&dir, machine(), vector_now()).is_active());
    }

    #[test]
    fn no_file_means_no_key_and_whitespace_only_too() {
        let dir = temp_dir("nokey");
        assert_eq!(check_startup(&dir, machine(), vector_now()), LicenseStatus::NoKey);
        fs::write(license_path(&dir), "  \n\t ").unwrap();
        assert_eq!(check_startup(&dir, machine(), vector_now()), LicenseStatus::NoKey);
        // The activation screen must not depend on the machine id being readable.
        let other = temp_dir("nokey-nomachine");
        let status = check_startup(&other, Err("no id".into()), vector_now());
        assert_eq!(status, LicenseStatus::NoKey);
        assert!(!status.is_active());
        assert_eq!(status.name(), "no_key");
        assert_eq!(status.lock_code(), None);
    }

    #[test]
    fn a_valid_key_is_active_with_its_payload() {
        let dir = temp_dir("valid");
        save_key(&dir, &vector("valid")).unwrap();
        let status = check_startup(&dir, machine(), vector_now());
        match &status {
            LicenseStatus::Active(payload) => assert_eq!(payload.machine, MACHINE),
            other => panic!("expected Active, got {other:?}"),
        }
        assert!(status.is_active());
        assert_eq!(status.name(), "active");
    }

    #[test]
    fn a_tampered_file_is_locked() {
        let dir = temp_dir("tampered");
        // The shared "tampered" vector: well-formed, but the payload no longer matches the signature.
        fs::write(license_path(&dir), vector("tampered")).unwrap();
        let status = check_startup(&dir, machine(), vector_now());
        assert_eq!(status, LicenseStatus::Locked("bad_signature".to_string()));
        assert!(!status.is_active());
        assert_eq!(status.name(), "locked");
        assert_eq!(status.lock_code(), Some("bad_signature"));
    }

    #[test]
    fn editing_one_character_of_a_valid_key_locks_it() {
        let dir = temp_dir("edited");
        let key = vector("valid");
        save_key(&dir, &key).unwrap();
        assert!(check_startup(&dir, machine(), vector_now()).is_active());
        // Change one character in the middle of the payload part (never the last one: its trailing bits
        // could turn the key into a different kind of error).
        let mut chars: Vec<char> = key.chars().collect();
        let i = key.find('.').unwrap() / 2;
        chars[i] = if chars[i] == 'A' { 'B' } else { 'A' };
        fs::write(license_path(&dir), chars.into_iter().collect::<String>()).unwrap();
        let status = check_startup(&dir, machine(), vector_now());
        assert!(!status.is_active());
        assert!(status.lock_code().is_some());
    }

    #[test]
    fn garbage_in_the_file_is_locked_as_malformed() {
        let dir = temp_dir("garbage");
        fs::write(license_path(&dir), "this is not a key").unwrap();
        assert_eq!(
            check_startup(&dir, machine(), vector_now()),
            LicenseStatus::Locked("malformed".to_string())
        );
    }

    #[test]
    fn a_file_that_cannot_be_a_key_file_is_damaged() {
        let too_big = temp_dir("too-big");
        fs::write(license_path(&too_big), vec![b'a'; 100_000]).unwrap();
        assert_eq!(
            check_startup(&too_big, machine(), vector_now()),
            LicenseStatus::Locked(CODE_DAMAGED.to_string())
        );

        let not_text = temp_dir("not-text");
        fs::write(license_path(&not_text), [0xFFu8, 0xFE, 0x00, 0x80]).unwrap();
        assert_eq!(
            check_startup(&not_text, machine(), vector_now()),
            LicenseStatus::Locked(CODE_DAMAGED.to_string())
        );
    }

    #[test]
    fn another_computers_key_is_locked_as_wrong_machine() {
        let dir = temp_dir("wrong-machine");
        save_key(&dir, &vector("valid")).unwrap();
        let status = check_startup(&dir, Ok("AAAA-BBBB-CCCC-DDDD".to_string()), vector_now());
        assert_eq!(status, LicenseStatus::Locked("wrong_machine".to_string()));
    }

    #[test]
    fn an_unreadable_machine_id_locks_a_stored_key() {
        let dir = temp_dir("no-machine");
        save_key(&dir, &vector("valid")).unwrap();
        let status = check_startup(&dir, Err("no machine id".to_string()), vector_now());
        assert_eq!(status, LicenseStatus::Locked(CODE_MACHINE_ID.to_string()));
    }

    #[test]
    fn an_expired_key_is_locked() {
        let dir = temp_dir("expired");
        save_key(&dir, &vector("expired")).unwrap();
        assert_eq!(
            check_startup(&dir, machine(), vector_now()),
            LicenseStatus::Locked("expired".to_string())
        );
    }

    #[test]
    fn a_rolled_back_clock_is_locked_at_the_next_start() {
        let dir = temp_dir("rollback");
        save_key(&dir, &vector("valid")).unwrap();
        let now = vector_now();
        assert!(check_startup(&dir, machine(), now).is_active());
        // Next start, the clock says it is a day earlier.
        let status = check_startup(&dir, machine(), now - Duration::days(1));
        assert_eq!(status, LicenseStatus::Locked("clock_rolled_back".to_string()));
    }

    #[test]
    fn the_state_caches_the_verdict_and_refresh_replaces_it() {
        let dir = temp_dir("cache");
        let state = LicenseState::new(check_startup(&dir, machine(), vector_now()));
        assert_eq!(state.status(), LicenseStatus::NoKey);
        assert!(!state.is_active());

        // The file changes behind the cache: the cache does not notice until refresh.
        save_key(&dir, &vector("valid")).unwrap();
        assert_eq!(state.status(), LicenseStatus::NoKey);
        let fresh = state.refresh(&dir, machine(), vector_now());
        assert!(fresh.is_active());
        assert!(state.is_active());
        assert_eq!(state.status(), fresh);

        // Tampering is caught by the next refresh, and the cache locks.
        fs::write(license_path(&dir), vector("tampered")).unwrap();
        state.refresh(&dir, machine(), vector_now());
        assert!(!state.is_active());
        assert_eq!(state.status().lock_code(), Some("bad_signature"));
    }

    #[test]
    fn set_replaces_the_verdict() {
        let state = LicenseState::new(LicenseStatus::NoKey);
        state.set(LicenseStatus::Locked("expired".to_string()));
        assert_eq!(state.status(), LicenseStatus::Locked("expired".to_string()));
    }

    #[test]
    fn a_poisoned_cache_fails_closed() {
        let dir = temp_dir("poison");
        save_key(&dir, &vector("valid")).unwrap();
        let state = Arc::new(LicenseState::new(check_startup(&dir, machine(), vector_now())));
        assert!(state.is_active());

        let clone = Arc::clone(&state);
        let _ = std::thread::spawn(move || {
            let _guard = clone.0.lock().unwrap();
            panic!("poison the cache");
        })
        .join();

        assert!(!state.is_active());
        assert_eq!(state.status(), LicenseStatus::Locked(CODE_STATE.to_string()));
    }
}
