//! Activation (P4-15): what the three open commands do, without Tauri so it can be tested.
//!
//! After a successful activation the stored license request (request id + status token, `pending.rs`) is deleted
//! (P4-29): the request has done its job, and a token that is no longer needed should not stay on disk. This
//! holds for a pasted key and for a key that arrived through "Check approval" alike, because both go through
//! `activate`. Deleting is best effort: if it fails, the activation still stands (a leftover ticket is harmless,
//! it can only ask the website about a request that is already answered).
//!
//! `activate` follows the order fixed in P4-10: the pasted key is verified FIRST (the whole chain, steps 1 to 8,
//! on this computer, now) and only a key that passes is written to `license.dat`; then the cached verdict is
//! switched to `Active`. A refused key changes nothing: not the file, not the cache. Whitespace in what was
//! pasted (line breaks from an email, spaces) is removed first (spec section 1).
//!
//! Errors reach the screen as `license: <code>` (`AppError::Validation`), where `<code>` is the stable spec
//! code (`malformed`, `unknown_kid`, `bad_signature`, `wrong_machine`, `expired`, `clock_rolled_back`, ...) or
//! `machine_id` / `storage`. P4-18 turns each code into a sentence.

use chrono::{DateTime, Utc};
use serde::Serialize;

use super::clock::verify_full;
use super::pending;
use super::revoked::is_revoked;
use super::state::{LicenseState, LicenseStatus, CODE_MACHINE_ID, CODE_REVOKED};
use super::store::save_key;
use super::clean_key;
use crate::errors::AppError;

/// What the activation screen is told. Only facts from a verified key are ever filled in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ActivationStatus {
    /// `no_key`, `active` or `locked`.
    pub status: String,
    /// Why it is locked (`LicenseStatus::Locked`), else `None`.
    pub lock_code: Option<String>,
    pub customer: Option<String>,
    pub license_id: Option<String>,
    /// `YYYY-MM-DDTHH:MM:SSZ`.
    pub issued: Option<String>,
    /// `None` for a perpetual license (and for every non-active status).
    pub expires: Option<String>,
}

fn time_text(time: DateTime<Utc>) -> String {
    time.format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

/// The screen's view of a verdict.
pub fn describe(status: &LicenseStatus) -> ActivationStatus {
    let mut out = ActivationStatus {
        status: status.name().to_string(),
        lock_code: status.lock_code().map(str::to_string),
        customer: None,
        license_id: None,
        issued: None,
        expires: None,
    };
    if let LicenseStatus::Active(payload) = status {
        out.customer = Some(payload.customer.clone());
        out.license_id = Some(payload.id.clone());
        out.issued = Some(time_text(payload.issued));
        out.expires = payload.expires.map(time_text);
    }
    out
}

/// Why `activate` refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActivateError {
    /// The key failed a step; the code is the spec code (`FullError::code`).
    Rejected(String),
    /// This computer gave no machine id.
    MachineId,
    /// The key is good but could not be written.
    Storage(String),
}

impl ActivateError {
    pub fn code(&self) -> &str {
        match self {
            ActivateError::Rejected(code) => code,
            ActivateError::MachineId => CODE_MACHINE_ID,
            ActivateError::Storage(_) => "storage",
        }
    }
}

impl From<ActivateError> for AppError {
    fn from(e: ActivateError) -> Self {
        AppError::Validation(format!("license: {}", e.code()))
    }
}

/// Verify `pasted`, store it, unlock, then delete the stored request ticket. See the module comment for the order.
pub fn activate(
    state: &LicenseState,
    app_data_dir: &std::path::Path,
    pasted: &str,
    machine: Result<String, String>,
    now: DateTime<Utc>,
) -> Result<ActivationStatus, ActivateError> {
    let key = clean_key(pasted);
    let machine = machine.map_err(|_| ActivateError::MachineId)?;
    let payload = verify_full(app_data_dir, &key, &machine, now)
        .map_err(|e| ActivateError::Rejected(e.code().to_string()))?;
    // P4-32: pasting the key the cloud revoked must not bring it back; a NEW key (new license id) is fine.
    if is_revoked(app_data_dir, &payload.id) {
        return Err(ActivateError::Rejected(CODE_REVOKED.to_string()));
    }
    save_key(app_data_dir, &key).map_err(|e| ActivateError::Storage(e.to_string()))?;
    let status = LicenseStatus::Active(payload);
    state.set(status.clone());
    // P4-29: the request is answered; its token is not needed any more. A failure here must not undo the
    // activation, so the error is ignored.
    let _ = pending::remove(app_data_dir);
    Ok(describe(&status))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::license::state::check_startup;
    use crate::license::store::{license_path, load_key};
    use chrono::Duration;
    use serde_json::Value;
    use std::fs;
    use std::path::PathBuf;

    const VECTORS: &str = include_str!("../../../tests/license_vectors.json");
    const MACHINE: &str = "7K2M-9QXD-4TPA-H3WZ";

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("natra-activate-{}-{}", tag, crate::ids::new_id()));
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

    /// A fresh install: no key, startup check done.
    fn fresh(tag: &str) -> (PathBuf, LicenseState) {
        let dir = temp_dir(tag);
        let state = LicenseState::new(check_startup(&dir, machine(), now()));
        assert_eq!(state.status(), LicenseStatus::NoKey);
        (dir, state)
    }

    #[test]
    fn a_valid_key_activates_stores_the_file_and_unlocks() {
        let (dir, state) = fresh("ok");
        let key = vector("valid");
        let shown = activate(&state, &dir, &key, machine(), now()).unwrap();
        assert_eq!(shown.status, "active");
        assert_eq!(shown.lock_code, None);
        assert!(shown.customer.is_some());
        assert!(shown.license_id.is_some());
        assert!(shown.issued.unwrap().ends_with('Z'));
        assert!(state.is_active());
        assert!(license_path(&dir).exists());
        assert_eq!(load_key(&dir).unwrap(), Some(key));
        // The stored file really is enough for the next start.
        assert!(check_startup(&dir, machine(), now()).is_active());
    }

    #[test]
    fn pasted_whitespace_and_line_breaks_are_removed() {
        let (dir, state) = fresh("whitespace");
        let key = vector("valid");
        let (head, tail) = key.split_at(key.len() / 2);
        let pasted = format!("  {head}\r\n {tail}\n");
        assert!(activate(&state, &dir, &pasted, machine(), now()).is_ok());
        assert_eq!(load_key(&dir).unwrap(), Some(key));
    }

    #[test]
    fn a_tampered_key_is_refused_and_nothing_changes() {
        let (dir, state) = fresh("tampered");
        let err = activate(&state, &dir, &vector("tampered"), machine(), now()).unwrap_err();
        assert_eq!(err, ActivateError::Rejected("bad_signature".to_string()));
        assert_eq!(err.code(), "bad_signature");
        assert!(!license_path(&dir).exists());
        assert_eq!(state.status(), LicenseStatus::NoKey);
        assert_eq!(AppError::from(err).to_string(), "validation error: license: bad_signature");
    }

    #[test]
    fn expired_wrong_machine_and_junk_are_refused_with_their_codes() {
        let (dir, state) = fresh("codes");
        assert_eq!(
            activate(&state, &dir, &vector("expired"), machine(), now()).unwrap_err().code(),
            "expired"
        );
        assert_eq!(
            activate(&state, &dir, &vector("valid"), Ok("AAAA-BBBB-CCCC-DDDD".into()), now())
                .unwrap_err()
                .code(),
            "wrong_machine"
        );
        assert_eq!(activate(&state, &dir, "not a key", machine(), now()).unwrap_err().code(), "malformed");
        assert_eq!(activate(&state, &dir, "   ", machine(), now()).unwrap_err().code(), "malformed");
        assert!(!license_path(&dir).exists());
        assert_eq!(state.status(), LicenseStatus::NoKey);
    }

    #[test]
    fn no_machine_id_is_refused_before_anything_is_checked() {
        let (dir, state) = fresh("machine-id");
        let err = activate(&state, &dir, &vector("valid"), Err("none".into()), now()).unwrap_err();
        assert_eq!(err, ActivateError::MachineId);
        assert_eq!(err.code(), "machine_id");
        assert!(!license_path(&dir).exists());
    }

    #[test]
    fn a_refused_key_does_not_replace_a_working_one() {
        let (dir, state) = fresh("keeps-old");
        activate(&state, &dir, &vector("valid"), machine(), now()).unwrap();
        let err = activate(&state, &dir, &vector("tampered"), machine(), now()).unwrap_err();
        assert_eq!(err.code(), "bad_signature");
        assert!(state.is_active());
        assert_eq!(load_key(&dir).unwrap(), Some(vector("valid")));
    }

    #[test]
    fn activating_again_with_a_valid_key_is_fine() {
        let (dir, state) = fresh("twice");
        activate(&state, &dir, &vector("valid"), machine(), now()).unwrap();
        assert!(activate(&state, &dir, &vector("valid"), machine(), now() + Duration::minutes(1)).is_ok());
        assert!(state.is_active());
    }

    #[test]
    fn a_locked_app_can_be_activated_with_a_good_key() {
        // The whole point of keeping `activate` open: expired/damaged -> paste a new key -> working again.
        let dir = temp_dir("relock");
        fs::write(license_path(&dir), vector("tampered")).unwrap();
        let state = LicenseState::new(check_startup(&dir, machine(), now()));
        assert_eq!(state.status().lock_code(), Some("bad_signature"));
        activate(&state, &dir, &vector("valid"), machine(), now()).unwrap();
        assert!(state.is_active());
        assert_eq!(load_key(&dir).unwrap(), Some(vector("valid")));
    }

    #[test]
    fn a_revoked_key_cannot_be_activated_again() {
        // P4-32: the same key pasted again after the cloud revoked it is refused with `revoked`, and nothing changes.
        let (dir, state) = fresh("revoked");
        activate(&state, &dir, &vector("valid"), machine(), now()).unwrap();
        let id = match state.status() {
            LicenseStatus::Active(p) => p.id,
            other => panic!("expected Active, got {other:?}"),
        };
        crate::license::revoked::mark_revoked(&dir, &id).unwrap();
        state.set(LicenseStatus::Locked(CODE_REVOKED.to_string()));
        let err = activate(&state, &dir, &vector("valid"), machine(), now()).unwrap_err();
        assert_eq!(err.code(), "revoked");
        assert_eq!(state.status().lock_code(), Some("revoked"));
    }

    #[test]
    fn a_set_back_clock_cannot_activate() {
        let (dir, state) = fresh("clock");
        activate(&state, &dir, &vector("valid"), machine(), now()).unwrap();
        let err = activate(&state, &dir, &vector("valid"), machine(), now() - Duration::days(1)).unwrap_err();
        assert_eq!(err.code(), "clock_rolled_back");
    }

    fn ticket() -> pending::Ticket {
        pending::Ticket { request_id: "req_0123456789".into(), status_token: "tok-ABCDEFGHIJKLMNOP".into() }
    }

    #[test]
    fn activation_deletes_the_stored_request_ticket() {
        let (dir, state) = fresh("ticket-deleted");
        pending::save(&dir, &ticket()).unwrap();
        assert!(pending::pending_path(&dir).exists());
        activate(&state, &dir, &vector("valid"), machine(), now()).unwrap();
        assert!(!pending::pending_path(&dir).exists());
        assert_eq!(pending::load(&dir).unwrap(), None);
        assert!(state.is_active());
    }

    #[test]
    fn a_refused_key_keeps_the_request_ticket() {
        let (dir, state) = fresh("ticket-kept");
        pending::save(&dir, &ticket()).unwrap();
        for key in [vector("tampered"), vector("expired"), "not a key".to_string()] {
            assert!(activate(&state, &dir, &key, machine(), now()).is_err());
            assert_eq!(pending::load(&dir).unwrap(), Some(ticket()));
        }
        assert!(activate(&state, &dir, &vector("valid"), Ok("AAAA-BBBB-CCCC-DDDD".into()), now()).is_err());
        assert_eq!(pending::load(&dir).unwrap(), Some(ticket()));
        assert!(activate(&state, &dir, &vector("valid"), Err("none".into()), now()).is_err());
        assert_eq!(pending::load(&dir).unwrap(), Some(ticket()));
    }

    #[test]
    fn a_ticket_that_cannot_be_deleted_does_not_undo_the_activation() {
        let (dir, state) = fresh("ticket-stuck");
        // A directory where the ticket file should be: remove_file fails with something other than NotFound.
        fs::create_dir_all(pending::pending_path(&dir)).unwrap();
        let shown = activate(&state, &dir, &vector("valid"), machine(), now()).unwrap();
        assert_eq!(shown.status, "active");
        assert!(state.is_active());
        assert_eq!(load_key(&dir).unwrap(), Some(vector("valid")));
    }

    #[test]
    fn activating_with_no_ticket_is_fine_and_leaves_none() {
        let (dir, state) = fresh("ticket-none");
        assert_eq!(pending::load(&dir).unwrap(), None);
        activate(&state, &dir, &vector("valid"), machine(), now()).unwrap();
        assert_eq!(pending::load(&dir).unwrap(), None);
    }

    #[test]
    fn describe_shows_facts_only_for_an_active_license() {
        let none = describe(&LicenseStatus::NoKey);
        assert_eq!(none.status, "no_key");
        assert!(none.customer.is_none() && none.license_id.is_none() && none.lock_code.is_none());
        let locked = describe(&LicenseStatus::Locked("expired".into()));
        assert_eq!(locked.status, "locked");
        assert_eq!(locked.lock_code.as_deref(), Some("expired"));
        assert!(locked.customer.is_none() && locked.expires.is_none());
    }

    #[test]
    fn the_status_serializes_with_stable_field_names() {
        let json = serde_json::to_value(describe(&LicenseStatus::Locked("expired".into()))).unwrap();
        for field in ["status", "lock_code", "customer", "license_id", "issued", "expires"] {
            assert!(json.get(field).is_some(), "missing field {field}");
        }
        assert_eq!(json["status"], "locked");
        assert_eq!(json["lock_code"], "expired");
    }
}
