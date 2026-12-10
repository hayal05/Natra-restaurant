//! Tauri commands for activation (P4-15). These are the only commands that work without a valid license
//! (and without a login): the person needs them to GET a license. Thin wrappers over `license::activate`.
//! `save_license_request` (P4-20) lives here too; `request_license` and `check_license_request` join in P4-22 and P4-24.
//!
//! Do NOT add `require_license` or `require_session` here: the audit in `commands/mod.rs` expects the open
//! commands to be exactly the ones named in `LICENSE_OPEN_COMMANDS`.

use serde::Serialize;
use tauri::{AppHandle, Manager, State};

use crate::errors::{AppError, AppResult};
use crate::license::activate::{self, ActivationStatus};
use crate::license::gate::LicenseDir;
use crate::license::approval::{self, Checked};
use crate::license::online::{self, RequestSent};
use crate::license::request_file::{self, SavedRequest};
use crate::license::transport::ReqwestTransport;
use crate::license::website::WEBSITE_BASE_URL;
use crate::license::state::LicenseState;

/// Where the license stands, from the cached verdict: `no_key` (show the activation screen), `active`
/// (with customer, license id, issued and expiry) or `locked` (with the reason code).
#[tauri::command]
pub fn activation_status(license: State<LicenseState>) -> AppResult<ActivationStatus> {
    Ok(activate::describe(&license.status()))
}

/// Paste or import a key: it is verified first (signature, fields, this computer, expiry, clock) and only a
/// good key is saved and unlocks the app. A refused key changes nothing; the error text is
/// `license: <code>` (see `license::activate`).
#[tauri::command]
pub fn activate(
    license: State<LicenseState>,
    license_dir: State<LicenseDir>,
    key: String,
) -> AppResult<ActivationStatus> {
    Ok(activate::activate(
        &license,
        &license_dir.0,
        &key,
        crate::license::machine::machine_code(),
        chrono::Utc::now(),
    )?)
}

/// This computer's machine code (`XXXX-XXXX-XXXX-XXXX`), shown on the activation screen so the person can
/// copy it into a license request.
#[tauri::command]
pub fn machine_code() -> AppResult<String> {
    crate::license::machine::machine_code().map_err(AppError::Internal)
}

/// Saves the license request text (machine code, restaurant, contact) as a file in Downloads so it can be sent
/// from another device. The text holds no key and nothing secret; it must start with the request heading and
/// stay small (`license::request_file`). Never overwrites a file.
#[tauri::command]
pub fn save_license_request(app: AppHandle, text: String) -> AppResult<SavedRequest> {
    let downloads = app
        .path()
        .download_dir()
        .map_err(|e| AppError::Internal(format!("Downloads directory unavailable: {e}")))?;
    request_file::save_to_dir(&downloads, &text)
}

/// "Request activation key": sends the machine code, restaurant name and contact to the license website and
/// keeps the returned request id + status token on this computer (`license::pending`). Resolves to
/// `{request_id}` (the token never reaches the screen). Errors are `license request: <code>`
/// (`license::online::OnlineError::code`). Open: no license, no login. `async` so the network wait never
/// blocks the window.
#[tauri::command]
pub async fn request_license(
    license_dir: State<'_, LicenseDir>,
    restaurant: String,
    contact: String,
) -> AppResult<RequestSent> {
    let dir = license_dir.0.clone();
    let transport = ReqwestTransport::new().map_err(|e| AppError::Validation(format!("license request: {}", e.code())))?;
    Ok(online::request_license(
        &transport,
        WEBSITE_BASE_URL,
        &dir,
        crate::license::machine::machine_code(),
        &restaurant,
        &contact,
    )
    .await?)
}

/// Fallback when the request was made on the website: the person pastes the request id and status token shown
/// there. Only their shape is checked; they replace any stored ticket. Open command.
#[tauri::command]
pub fn link_license_request(
    license_dir: State<LicenseDir>,
    request_id: String,
    status_token: String,
) -> AppResult<RequestSent> {
    Ok(online::link_request(&license_dir.0, &request_id, &status_token)?)
}

/// The request waiting for approval on this computer (`{request_id}`), or `null`. Never returns the token.
/// Open command.
#[tauri::command]
pub fn pending_license_request(license_dir: State<LicenseDir>) -> AppResult<Option<RequestSent>> {
    Ok(online::pending_request(&license_dir.0))
}

/// What "Check approval" tells the screen. The key itself never goes to the screen: when the answer is
/// `approved`, the backend verifies and saves it (P4-25) and `activated` says whether that worked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CheckResult {
    /// `pending`, `approved`, `rejected` or `unknown`.
    pub status: String,
    /// The admin's short reason when `rejected` (sanitized), else empty.
    pub reason: String,
    /// `true` only when the website approved AND the key passed the whole local check: it is saved and the
    /// app is unlocked (`activation` then holds the facts of the license).
    pub activated: bool,
    /// When `approved` but the key was refused by the local check: the spec code (`bad_signature`,
    /// `wrong_machine`, `expired`, `clock_rolled_back`, `storage`, ...). Empty otherwise.
    pub key_error: String,
    /// The verified license facts when `activated`, else `null`.
    pub activation: Option<ActivationStatus>,
}

impl From<Checked> for CheckResult {
    fn from(checked: Checked) -> Self {
        let status = checked.name().to_string();
        let mut out = CheckResult { status, reason: String::new(), activated: false, key_error: String::new(), activation: None };
        match checked {
            Checked::Rejected { reason } => out.reason = reason,
            Checked::Activated(shown) => {
                out.activated = true;
                out.activation = Some(shown);
            }
            Checked::KeyRefused(refused) => out.key_error = refused.code().to_string(),
            Checked::Pending | Checked::Unknown => {}
        }
        out
    }
}

/// "Check approval": asks the license website about the stored request (`license::approval`). On `approved`
/// the returned key is NOT trusted: it goes through `activate::activate` (signature, this computer, expiry,
/// clock) and only a key that passes is saved and unlocks the app (P4-25); the stored request ticket is then
/// deleted (P4-29). A refused key changes nothing (the ticket stays) and is reported as `key_error`. Errors are `license request: <code>` (`no_request`, `offline`, `timeout`,
/// `rate_limited`, `bad_response`, ...). Open command.
#[tauri::command]
pub async fn check_license_request(
    license: State<'_, LicenseState>,
    license_dir: State<'_, LicenseDir>,
) -> AppResult<CheckResult> {
    let dir = license_dir.0.clone();
    let transport = ReqwestTransport::new().map_err(|e| AppError::Validation(format!("license request: {}", e.code())))?;
    let checked = approval::check_and_activate(
        &transport,
        WEBSITE_BASE_URL,
        &dir,
        crate::license::machine::machine_code(),
        &license,
        chrono::Utc::now(),
    )
    .await?;
    Ok(checked.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::license::activate::ActivateError;

    #[test]
    fn check_result_for_each_outcome() {
        let pending = CheckResult::from(Checked::Pending);
        assert_eq!((pending.status.as_str(), pending.activated, pending.key_error.as_str()), ("pending", false, ""));
        let rejected = CheckResult::from(Checked::Rejected { reason: "no".into() });
        assert_eq!((rejected.status.as_str(), rejected.reason.as_str(), rejected.activated), ("rejected", "no", false));
        assert_eq!(CheckResult::from(Checked::Unknown).status, "unknown");
        let refused = CheckResult::from(Checked::KeyRefused(ActivateError::Rejected("bad_signature".into())));
        assert_eq!(refused.status, "approved");
        assert!(!refused.activated && refused.activation.is_none());
        assert_eq!(refused.key_error, "bad_signature");
    }

    #[test]
    fn check_result_serializes_with_stable_field_names_and_no_key() {
        let json = serde_json::to_value(CheckResult::from(Checked::Pending)).unwrap();
        for field in ["status", "reason", "activated", "key_error", "activation"] {
            assert!(json.get(field).is_some(), "missing field {field}");
        }
        assert!(json.get("license").is_none() && json.get("key").is_none());
    }
}
