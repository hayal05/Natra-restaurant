//! "Check approval" (P4-24, docs/OFFLINE_SYNC_PLAN.md section 15b): ask the website how the stored request is
//! doing. `POST /api/license/status` with `{request_id, status_token, machine_code}` answers
//! `{status, license?, reason?}`.
//!
//! What the app does with the answer:
//! - `pending` -> `Approval::Pending`.
//! - `approved` -> `Approval::Approved { license }`: the text is UNTRUSTED. This module only checks that it is
//!   present and a sane size. `check_request` alone unlocks nothing; `check_and_activate` (P4-25) hands the text
//!   to `activate::activate`, which verifies it exactly like a pasted key (signature, this computer, expiry,
//!   clock) before anything is saved or unlocked. The server's word `approved` is never enough by itself.
//! - `rejected` -> `Approval::Rejected { reason }` (sanitized, cut to 200 characters).
//! - anything else (unknown status text, 404, 410, other 4xx) -> `Approval::Unknown`: ONE generic outcome, so a
//!   guess at somebody else's request id learns nothing (the server answers the same way).
//! - 429 -> `rate_limited`; 5xx or an unreadable answer -> `bad_response`; no network -> `offline`/`timeout`.
//!
//! `check_request` leaves the stored ticket alone in every case. After a successful activation (`activate::activate`,
//! P4-29) the ticket is deleted; a refused key, an error or any other answer keeps it.

use std::path::Path;

use chrono::{DateTime, Utc};
use serde_json::{json, Value};

use super::activate::{self, ActivateError, ActivationStatus};
use super::machine::is_valid_machine_code;
use super::online::{sanitize_text, server_message, OnlineError, MAX_SERVER_TEXT_CHARS};
use super::pending;
use super::state::LicenseState;
use super::transport::{HttpReply, Transport};
use super::website::{endpoint, STATUS_PATH};

/// A key is at most 4096 characters (docs/LICENSE_FORMAT.md); anything bigger in a reply is not one.
pub const MAX_LICENSE_CHARS: usize = 8 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Approval {
    Pending,
    /// UNVERIFIED key text from the server.
    Approved { license: String },
    Rejected { reason: String },
    Unknown,
}

impl Approval {
    pub fn name(&self) -> &'static str {
        match self {
            Approval::Pending => "pending",
            Approval::Approved { .. } => "approved",
            Approval::Rejected { .. } => "rejected",
            Approval::Unknown => "unknown",
        }
    }
}

fn interpret(reply: &HttpReply) -> Result<Approval, OnlineError> {
    match reply.status {
        200 => {}
        429 => return Err(OnlineError::RateLimited),
        400..=499 => return Ok(Approval::Unknown),
        _ => return Err(OnlineError::BadResponse),
    }
    let value: Value = serde_json::from_slice(&reply.body).map_err(|_| OnlineError::BadResponse)?;
    let status = value.get("status").and_then(Value::as_str).ok_or(OnlineError::BadResponse)?;
    match status {
        "pending" => Ok(Approval::Pending),
        "approved" => {
            let license = value.get("license").and_then(Value::as_str).ok_or(OnlineError::BadResponse)?;
            let license = license.trim();
            if license.is_empty() || license.chars().count() > MAX_LICENSE_CHARS {
                return Err(OnlineError::BadResponse);
            }
            Ok(Approval::Approved { license: license.to_string() })
        }
        "rejected" => {
            let reason = match value.get("reason").and_then(Value::as_str) {
                Some(text) => sanitize_text(text, MAX_SERVER_TEXT_CHARS),
                None => server_message(&reply.body),
            };
            Ok(Approval::Rejected { reason })
        }
        _ => Ok(Approval::Unknown),
    }
}

/// Ask the website about the stored request. `Err(NoRequest)` when nothing is stored (and nothing is sent).
pub async fn check_request<T: Transport>(
    transport: &T,
    base_url: &str,
    app_data_dir: &Path,
    machine: Result<String, String>,
) -> Result<Approval, OnlineError> {
    let machine = machine.map_err(|_| OnlineError::MachineId)?;
    if !is_valid_machine_code(&machine) {
        return Err(OnlineError::MachineId);
    }
    let ticket = match pending::load(app_data_dir) {
        Ok(Some(ticket)) => ticket,
        // Nothing stored, or the file is damaged: either way there is no request to ask about.
        Ok(None) | Err(_) => return Err(OnlineError::NoRequest),
    };
    let body = json!({
        "request_id": ticket.request_id,
        "status_token": ticket.status_token,
        "machine_code": machine,
    })
    .to_string();
    let reply = transport
        .post_json(&endpoint(base_url, STATUS_PATH), body)
        .await
        .map_err(OnlineError::Transport)?;
    interpret(&reply)
}

/// What "Check approval" ends with once an `approved` answer has been put through verification (P4-25).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Checked {
    Pending,
    Rejected { reason: String },
    Unknown,
    /// The website approved AND the key passed the whole local check: it is saved and the app is unlocked.
    Activated(ActivationStatus),
    /// The website said `approved` but the key it sent failed local verification (`bad_signature`,
    /// `wrong_machine`, `expired`, ...). Nothing was saved, the cached verdict did not change.
    KeyRefused(ActivateError),
}

impl Checked {
    /// The words the screen uses: `pending`, `approved`, `rejected`, `unknown`. A refused key is still
    /// `approved` (that is what the server said); the screen tells the two apart by `KeyRefused`.
    pub fn name(&self) -> &'static str {
        match self {
            Checked::Pending => "pending",
            Checked::Activated(_) | Checked::KeyRefused(_) => "approved",
            Checked::Rejected { .. } => "rejected",
            Checked::Unknown => "unknown",
        }
    }
}

/// `check_request`, then, ONLY for `approved`, `activate::activate` on the returned text: the same verification
/// as a pasted key, in the same order (verify first, save second, unlock last). Whatever the server answers,
/// nothing is believed until the signature, this computer, the expiry and the clock all pass; a refused key
/// leaves `license.dat` and the cached verdict exactly as they were. Network and answer errors are returned
/// as `OnlineError` and change nothing. The request ticket is deleted only after a successful activation
/// (P4-29, done by `activate::activate`); in every other case it is kept so the person can ask again.
pub async fn check_and_activate<T: Transport>(
    transport: &T,
    base_url: &str,
    app_data_dir: &Path,
    machine: Result<String, String>,
    state: &LicenseState,
    now: DateTime<Utc>,
) -> Result<Checked, OnlineError> {
    match check_request(transport, base_url, app_data_dir, machine.clone()).await? {
        Approval::Pending => Ok(Checked::Pending),
        Approval::Rejected { reason } => Ok(Checked::Rejected { reason }),
        Approval::Unknown => Ok(Checked::Unknown),
        Approval::Approved { license } => Ok(match activate::activate(state, app_data_dir, &license, machine, now) {
            Ok(shown) => Checked::Activated(shown),
            Err(refused) => Checked::KeyRefused(refused),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::license::online::fake::Fake;
    use crate::license::transport::TransportError;
    use std::path::PathBuf;

    const CODE: &str = "ABCD-EFGH-JKLM-NP23";
    const BASE: &str = "https://site.test";

    fn temp_dir(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("natra-approval-{}-{}", tag, crate::ids::new_id()))
    }

    fn with_ticket(tag: &str) -> PathBuf {
        let dir = temp_dir(tag);
        pending::save(&dir, &pending::Ticket { request_id: "req_0123456789".into(), status_token: "tok-ABCDEFGHIJKLMNOP".into() }).unwrap();
        dir
    }

    async fn check(fake: &Fake, dir: &Path) -> Result<Approval, OnlineError> {
        check_request(fake, BASE, dir, Ok(CODE.to_string())).await
    }

    #[tokio::test]
    async fn pending() {
        let dir = with_ticket("pending");
        let fake = Fake::new(vec![Fake::json(200, r#"{"status":"pending"}"#)]);
        assert_eq!(check(&fake, &dir).await, Ok(Approval::Pending));
        // the request carries the ticket and this computer's code, to the status URL
        let seen = fake.seen.lock().unwrap();
        assert_eq!(seen[0].0, "https://site.test/api/license/status");
        let body: Value = serde_json::from_str(&seen[0].1).unwrap();
        assert_eq!(body["request_id"], "req_0123456789");
        assert_eq!(body["status_token"], "tok-ABCDEFGHIJKLMNOP");
        assert_eq!(body["machine_code"], CODE);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn approved_returns_the_unverified_key_text_trimmed() {
        let dir = with_ticket("approved");
        let fake = Fake::new(vec![Fake::json(200, r#"{"status":"approved","license":"  abc.def \n"}"#)]);
        assert_eq!(check(&fake, &dir).await, Ok(Approval::Approved { license: "abc.def".into() }));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn approved_without_a_usable_key_is_a_bad_response() {
        let dir = with_ticket("badapproved");
        let too_long = format!(r#"{{"status":"approved","license":"{}"}}"#, "a".repeat(MAX_LICENSE_CHARS + 1));
        for body in [
            r#"{"status":"approved"}"#.to_string(),
            r#"{"status":"approved","license":""}"#.to_string(),
            r#"{"status":"approved","license":"   "}"#.to_string(),
            r#"{"status":"approved","license":42}"#.to_string(),
            too_long,
        ] {
            let fake = Fake::new(vec![Fake::json(200, &body)]);
            assert_eq!(check(&fake, &dir).await, Err(OnlineError::BadResponse), "{}", &body[..body.len().min(60)]);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn rejected_carries_a_sanitized_reason() {
        let dir = with_ticket("rejected");
        let fake = Fake::new(vec![Fake::json(200, "{\"status\":\"rejected\",\"reason\":\"Not  a customer\\u0007\\nof ours\"}")]);
        assert_eq!(check(&fake, &dir).await, Ok(Approval::Rejected { reason: "Not a customer of ours".into() }));
        let fake = Fake::new(vec![Fake::json(200, r#"{"status":"rejected"}"#)]);
        assert_eq!(check(&fake, &dir).await, Ok(Approval::Rejected { reason: String::new() }));
        let long = format!(r#"{{"status":"rejected","reason":"{}"}}"#, "r".repeat(500));
        let fake = Fake::new(vec![Fake::json(200, &long)]);
        match check(&fake, &dir).await {
            Ok(Approval::Rejected { reason }) => assert_eq!(reason.chars().count(), MAX_SERVER_TEXT_CHARS),
            other => panic!("{other:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn unknown_is_one_generic_outcome() {
        let dir = with_ticket("unknown");
        for reply in [
            Fake::json(200, r#"{"status":"expired"}"#),
            Fake::json(200, r#"{"status":"Approved","license":"abc.def"}"#), // exact words only
            Fake::json(404, "{}"),
            Fake::json(410, r#"{"error":"gone"}"#),
            Fake::json(403, "nope"),
            Fake::json(401, ""),
        ] {
            let fake = Fake::new(vec![reply]);
            assert_eq!(check(&fake, &dir).await, Ok(Approval::Unknown));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn rate_limit_server_errors_and_garbage() {
        let dir = with_ticket("errors");
        let cases: Vec<(Result<HttpReply, TransportError>, &str)> = vec![
            (Fake::json(429, "{}"), "rate_limited"),
            (Fake::json(500, "{}"), "bad_response"),
            (Fake::json(503, "<html>"), "bad_response"),
            (Fake::json(200, "not json"), "bad_response"),
            (Fake::json(200, "{}"), "bad_response"),
            (Fake::json(200, r#"{"status":5}"#), "bad_response"),
            (Err(TransportError::Offline("dns".into())), "offline"),
            (Err(TransportError::Timeout), "timeout"),
            (Err(TransportError::TooBig), "too_big"),
            (Err(TransportError::Other("tls".into())), "network"),
        ];
        for (reply, code) in cases {
            let fake = Fake::new(vec![reply]);
            let err = check(&fake, &dir).await.unwrap_err();
            assert_eq!(err.code(), code, "{err:?}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_redirect_is_never_followed_and_is_not_an_answer() {
        // The transport follows no redirects (transport.rs); a 3xx reaching this layer is just a bad reply.
        let dir = with_ticket("redirect");
        for status in [301, 302, 303, 307, 308] {
            let fake = Fake::new(vec![Fake::json(status, r#"{"status":"approved","license":"abc.def"}"#)]);
            assert_eq!(check(&fake, &dir).await, Err(OnlineError::BadResponse), "{status}");
            assert_eq!(fake.calls(), 1, "no second request for {status}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn nothing_stored_sends_nothing() {
        let dir = temp_dir("none");
        let fake = Fake::new(vec![]);
        assert_eq!(check(&fake, &dir).await, Err(OnlineError::NoRequest));
        assert_eq!(fake.calls(), 0);
        // a damaged ticket file counts as nothing stored
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(pending::pending_path(&dir), b"junk").unwrap();
        assert_eq!(check(&fake, &dir).await, Err(OnlineError::NoRequest));
        assert_eq!(fake.calls(), 0);
        // and a bad machine code stops before any read or send
        let dir2 = with_ticket("badmachine");
        assert_eq!(check_request(&fake, BASE, &dir2, Ok("nope".into())).await, Err(OnlineError::MachineId));
        assert_eq!(check_request(&fake, BASE, &dir2, Err("x".into())).await, Err(OnlineError::MachineId));
        assert_eq!(fake.calls(), 0);
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&dir2);
    }

    #[tokio::test]
    async fn the_ticket_survives_every_outcome() {
        let dir = with_ticket("kept");
        for reply in [
            Fake::json(200, r#"{"status":"pending"}"#),
            Fake::json(200, r#"{"status":"approved","license":"abc.def"}"#),
            Fake::json(200, r#"{"status":"rejected","reason":"no"}"#),
            Fake::json(404, "{}"),
            Err(TransportError::Timeout),
        ] {
            let fake = Fake::new(vec![reply]);
            let _ = check(&fake, &dir).await;
            assert!(pending::load(&dir).unwrap().is_some());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn names_are_the_words_the_screen_uses() {
        assert_eq!(Approval::Pending.name(), "pending");
        assert_eq!(Approval::Approved { license: "x".into() }.name(), "approved");
        assert_eq!(Approval::Rejected { reason: String::new() }.name(), "rejected");
        assert_eq!(Approval::Unknown.name(), "unknown");
    }

    // ---- P4-25: verify, save, unlock; never trust the response otherwise ----

    use crate::license::state::{check_startup, LicenseStatus};
    use crate::license::store::{license_path, load_key};

    const VECTORS: &str = include_str!("../../../tests/license_vectors.json");
    const VECTOR_MACHINE: &str = "7K2M-9QXD-4TPA-H3WZ";

    fn vector(name: &str) -> String {
        let all: Value = serde_json::from_str(VECTORS).unwrap();
        all["vectors"].as_array().unwrap().iter().find(|x| x["name"] == name).unwrap()["key"].as_str().unwrap().to_string()
    }

    fn vector_now() -> DateTime<Utc> {
        let all: Value = serde_json::from_str(VECTORS).unwrap();
        crate::license::payload::parse_time(all["now"].as_str().unwrap()).unwrap()
    }

    fn vector_machine() -> Result<String, String> {
        Ok(VECTOR_MACHINE.to_string())
    }

    /// A fresh install with a stored request ticket, ready to be asked about.
    fn fresh(tag: &str) -> (PathBuf, LicenseState) {
        let dir = with_ticket(tag);
        let state = LicenseState::new(check_startup(&dir, vector_machine(), vector_now()));
        assert_eq!(state.status(), LicenseStatus::NoKey);
        (dir, state)
    }

    fn approved_with(key: &str) -> Result<HttpReply, TransportError> {
        Fake::json(200, &format!(r#"{{"status":"approved","license":"{key}"}}"#))
    }

    async fn run(fake: &Fake, dir: &Path, state: &LicenseState) -> Result<Checked, OnlineError> {
        check_and_activate(fake, BASE, dir, vector_machine(), state, vector_now()).await
    }

    #[tokio::test]
    async fn an_approved_valid_key_is_verified_saved_and_unlocks() {
        let (dir, state) = fresh("act-ok");
        let key = vector("valid");
        let fake = Fake::new(vec![approved_with(&key)]);
        match run(&fake, &dir, &state).await.unwrap() {
            Checked::Activated(shown) => {
                assert_eq!(shown.status, "active");
                assert!(shown.customer.is_some() && shown.license_id.is_some());
            }
            other => panic!("{other:?}"),
        }
        assert!(state.is_active());
        assert_eq!(load_key(&dir).unwrap(), Some(key));
        // the saved file is enough for the next start
        assert!(check_startup(&dir, vector_machine(), vector_now()).is_active());
        // P4-29: the request is answered, so its ticket is gone, and a second check has nothing to ask about
        assert_eq!(pending::load(&dir).unwrap(), None);
        let again = Fake::new(vec![]);
        assert_eq!(run(&again, &dir, &state).await, Err(OnlineError::NoRequest));
        assert_eq!(again.calls(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_tampered_response_is_refused_and_changes_nothing() {
        let (dir, state) = fresh("act-tampered");
        let fake = Fake::new(vec![approved_with(&vector("tampered"))]);
        let result = run(&fake, &dir, &state).await.unwrap();
        assert_eq!(result, Checked::KeyRefused(ActivateError::Rejected("bad_signature".into())));
        assert_eq!(result.name(), "approved");
        assert!(!license_path(&dir).exists());
        assert_eq!(state.status(), LicenseStatus::NoKey);
        assert!(pending::load(&dir).unwrap().is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn an_approved_key_that_is_expired_junk_or_for_another_computer_is_refused() {
        let (dir, state) = fresh("act-codes");
        let cases = [
            (vector("expired"), "expired"),
            ("not-a-key".to_string(), "malformed"),
            ("abc.def".to_string(), "malformed"),
        ];
        for (key, code) in cases {
            let fake = Fake::new(vec![approved_with(&key)]);
            match run(&fake, &dir, &state).await.unwrap() {
                Checked::KeyRefused(refused) => assert_eq!(refused.code(), code, "{key}"),
                other => panic!("{other:?}"),
            }
        }
        let _ = std::fs::remove_dir_all(&dir);

        let (dir2, state2) = fresh("act-wrong-machine");
        let fake = Fake::new(vec![approved_with(&vector("valid"))]);
        // this computer's code differs from the one the key was issued for; the status call still needs a valid code
        let result = check_and_activate(&fake, BASE, &dir2, Ok(CODE.to_string()), &state2, vector_now()).await.unwrap();
        assert_eq!(result, Checked::KeyRefused(ActivateError::Rejected("wrong_machine".into())));
        assert!(!license_path(&dir2).exists());
        assert_eq!(state2.status(), LicenseStatus::NoKey);
        let _ = std::fs::remove_dir_all(&dir2);
    }

    #[tokio::test]
    async fn a_bad_approved_key_does_not_replace_a_working_one() {
        let (dir, state) = fresh("act-keeps");
        let good = vector("valid");
        let fake = Fake::new(vec![approved_with(&good)]);
        assert!(matches!(run(&fake, &dir, &state).await.unwrap(), Checked::Activated(_)));
        // activation deleted the ticket (P4-29); a new request is made later and its ticket stored again
        pending::save(&dir, &pending::Ticket { request_id: "req_0123456789".into(), status_token: "tok-ABCDEFGHIJKLMNOP".into() }).unwrap();
        let fake = Fake::new(vec![approved_with(&vector("tampered"))]);
        assert!(matches!(run(&fake, &dir, &state).await.unwrap(), Checked::KeyRefused(_)));
        // the refused key kept the new ticket
        assert!(pending::load(&dir).unwrap().is_some());
        assert!(state.is_active());
        assert_eq!(load_key(&dir).unwrap(), Some(good));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn pending_rejected_unknown_and_errors_never_touch_the_license() {
        let (dir, state) = fresh("act-untouched");
        let replies: Vec<Result<HttpReply, TransportError>> = vec![
            Fake::json(200, r#"{"status":"pending"}"#),
            Fake::json(200, r#"{"status":"rejected","reason":"no"}"#),
            Fake::json(200, r#"{"status":"expired"}"#),
            Fake::json(404, "{}"),
            Fake::json(500, "{}"),
            Fake::json(200, r#"{"status":"approved"}"#), // approved without a key
            Err(TransportError::Offline("dns".into())),
        ];
        for reply in replies {
            let fake = Fake::new(vec![reply]);
            let _ = run(&fake, &dir, &state).await;
            assert!(!license_path(&dir).exists());
            assert_eq!(state.status(), LicenseStatus::NoKey);
        }
        let fake = Fake::new(vec![Fake::json(200, r#"{"status":"pending"}"#)]);
        assert_eq!(run(&fake, &dir, &state).await, Ok(Checked::Pending));
        let fake = Fake::new(vec![Fake::json(200, r#"{"status":"rejected","reason":"Not a customer"}"#)]);
        assert_eq!(run(&fake, &dir, &state).await, Ok(Checked::Rejected { reason: "Not a customer".into() }));
        let fake = Fake::new(vec![Fake::json(404, "{}")]);
        assert_eq!(run(&fake, &dir, &state).await, Ok(Checked::Unknown));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn with_no_request_stored_nothing_is_sent_or_activated() {
        let dir = temp_dir("act-none");
        std::fs::create_dir_all(&dir).unwrap();
        let state = LicenseState::new(check_startup(&dir, vector_machine(), vector_now()));
        let fake = Fake::new(vec![]);
        assert_eq!(run(&fake, &dir, &state).await, Err(OnlineError::NoRequest));
        assert_eq!(fake.calls(), 0);
        assert_eq!(state.status(), LicenseStatus::NoKey);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn the_key_text_is_cleaned_like_a_pasted_key() {
        let (dir, state) = fresh("act-clean");
        let key = vector("valid");
        let (head, tail) = key.split_at(key.len() / 2);
        // the server's text may carry line breaks; JSON-escaped here
        let fake = Fake::new(vec![Fake::json(200, &format!(r#"{{"status":"approved","license":"{head}\r\n {tail}"}}"#))]);
        assert!(matches!(run(&fake, &dir, &state).await.unwrap(), Checked::Activated(_)));
        assert_eq!(load_key(&dir).unwrap(), Some(key));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn checked_names_are_the_words_the_screen_uses() {
        assert_eq!(Checked::Pending.name(), "pending");
        assert_eq!(Checked::Unknown.name(), "unknown");
        assert_eq!(Checked::Rejected { reason: String::new() }.name(), "rejected");
        assert_eq!(Checked::KeyRefused(ActivateError::MachineId).name(), "approved");
    }
}
