//! "Request activation key" from the app (P4-22, docs/OFFLINE_SYNC_PLAN.md section 15b). Sends the machine code,
//! restaurant name and contact to the website through a `Transport`, and keeps the returned `request_id` +
//! `status_token` in `pending.rs`. Nothing here signs, approves or unlocks anything: the key arrives later
//! through `approval.rs` (P4-24/P4-25) and is verified locally like any pasted key.
//!
//! Errors reach the screen as `license request: <code>` (`OnlineError::code`): `invalid: <sentence>`,
//! `machine_id`, `offline`, `timeout`, `too_big`, `network`, `rate_limited`, `refused`, `bad_response`, `storage`,
//! `no_request` (Check approval with nothing requested).

use std::path::Path;

use serde::Serialize;
use serde_json::{json, Value};

use super::machine::is_valid_machine_code;
use super::pending::{self, valid_id, Ticket};
use super::transport::{HttpReply, Transport, TransportError};
use super::website::{endpoint, REQUESTS_PATH};
use crate::errors::AppError;

pub const MAX_RESTAURANT_CHARS: usize = 100;
pub const MAX_CONTACT_CHARS: usize = 200;
/// A message from the server shown to the person is cut to this many characters.
pub const MAX_SERVER_TEXT_CHARS: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OnlineError {
    /// Our own check of what the person typed, as a sentence for the screen.
    Invalid(String),
    MachineId,
    Transport(TransportError),
    RateLimited,
    /// The server said no (4xx); the text is its short reason, sanitized, or empty.
    Refused(String),
    BadResponse,
    Storage(String),
    /// Check approval with no request stored on this computer (P4-24).
    NoRequest,
}

impl OnlineError {
    pub fn code(&self) -> String {
        match self {
            OnlineError::Invalid(message) => format!("invalid: {message}"),
            OnlineError::MachineId => "machine_id".into(),
            OnlineError::Transport(e) => e.code().into(),
            OnlineError::RateLimited => "rate_limited".into(),
            OnlineError::Refused(_) => "refused".into(),
            OnlineError::BadResponse => "bad_response".into(),
            OnlineError::Storage(_) => "storage".into(),
            OnlineError::NoRequest => "no_request".into(),
        }
    }
}

impl From<OnlineError> for AppError {
    fn from(e: OnlineError) -> Self {
        AppError::Validation(format!("license request: {}", e.code()))
    }
}

/// Printable text from the server or the person: control characters dropped, whitespace collapsed, cut to
/// `max` characters.
pub fn sanitize_text(text: &str, max: usize) -> String {
    let collapsed: String = text
        .chars()
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .filter(|c| !c.is_control())
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    collapsed.chars().take(max).collect()
}

fn has_control(text: &str) -> bool {
    text.chars().any(|c| c.is_control() && !c.is_whitespace())
}

/// The cleaned restaurant name and contact, or the first problem as a sentence (same rules as
/// `src/js/utils/license-request.js`).
pub fn check_fields(restaurant: &str, contact: &str) -> Result<(String, String), OnlineError> {
    if has_control(restaurant) || has_control(contact) {
        return Err(OnlineError::Invalid("Remove the special characters from the restaurant name and contact details.".into()));
    }
    let r = sanitize_text(restaurant, usize::MAX);
    let c = sanitize_text(contact, usize::MAX);
    if r.is_empty() {
        return Err(OnlineError::Invalid("Enter the restaurant name.".into()));
    }
    if r.chars().count() > MAX_RESTAURANT_CHARS {
        return Err(OnlineError::Invalid(format!("The restaurant name is too long (limit {MAX_RESTAURANT_CHARS} characters).")));
    }
    if c.is_empty() {
        return Err(OnlineError::Invalid("Enter a phone number or email we can reach you on.".into()));
    }
    if c.chars().count() > MAX_CONTACT_CHARS {
        return Err(OnlineError::Invalid(format!("The contact details are too long (limit {MAX_CONTACT_CHARS} characters).")));
    }
    Ok((r, c))
}

/// A short reason out of an error reply (`{"error": "..."}` or `{"reason": "..."}`), sanitized; empty if none.
pub(crate) fn server_message(body: &[u8]) -> String {
    let value: Value = match serde_json::from_slice(body) {
        Ok(v) => v,
        Err(_) => return String::new(),
    };
    for key in ["error", "reason", "message"] {
        if let Some(text) = value.get(key).and_then(Value::as_str) {
            return sanitize_text(text, MAX_SERVER_TEXT_CHARS);
        }
    }
    String::new()
}

/// What the screen is told after a request was sent. The token never leaves the Rust side.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RequestSent {
    pub request_id: String,
}

fn ticket_from_reply(reply: &HttpReply) -> Result<Ticket, OnlineError> {
    match reply.status {
        200 | 201 => {}
        429 => return Err(OnlineError::RateLimited),
        400..=499 => return Err(OnlineError::Refused(server_message(&reply.body))),
        _ => return Err(OnlineError::BadResponse),
    }
    let value: Value = serde_json::from_slice(&reply.body).map_err(|_| OnlineError::BadResponse)?;
    let id = value.get("request_id").and_then(Value::as_str).ok_or(OnlineError::BadResponse)?;
    let token = value.get("status_token").and_then(Value::as_str).ok_or(OnlineError::BadResponse)?;
    if !valid_id(id) || !valid_id(token) {
        return Err(OnlineError::BadResponse);
    }
    Ok(Ticket { request_id: id.to_string(), status_token: token.to_string() })
}

/// Send the request and store the ticket. A new request replaces any earlier stored one.
pub async fn request_license<T: Transport>(
    transport: &T,
    base_url: &str,
    app_data_dir: &Path,
    machine: Result<String, String>,
    restaurant: &str,
    contact: &str,
) -> Result<RequestSent, OnlineError> {
    let machine = machine.map_err(|_| OnlineError::MachineId)?;
    if !is_valid_machine_code(&machine) {
        return Err(OnlineError::MachineId);
    }
    let (restaurant, contact) = check_fields(restaurant, contact)?;
    let body = json!({ "machine_code": machine, "restaurant": restaurant, "contact": contact }).to_string();
    let reply = transport
        .post_json(&endpoint(base_url, REQUESTS_PATH), body)
        .await
        .map_err(OnlineError::Transport)?;
    let ticket = ticket_from_reply(&reply)?;
    pending::save(app_data_dir, &ticket).map_err(|e| OnlineError::Storage(e.to_string()))?;
    Ok(RequestSent { request_id: ticket.request_id })
}

/// Fallback (P4-23): the request was made on the website and its page showed a request id and a status token.
/// The person pastes both; they are checked for shape only (the website is the one that knows them) and stored
/// like a ticket from `request_license`. Replaces any earlier stored ticket.
pub fn link_request(app_data_dir: &Path, request_id: &str, status_token: &str) -> Result<RequestSent, OnlineError> {
    let id = pending::clean_id(request_id);
    let token = pending::clean_id(status_token);
    if id.is_empty() {
        return Err(OnlineError::Invalid("Paste the request ID.".into()));
    }
    if !valid_id(&id) {
        return Err(OnlineError::Invalid("That request ID does not look right. Copy it again from the website.".into()));
    }
    if token.is_empty() {
        return Err(OnlineError::Invalid("Paste the status token.".into()));
    }
    if !valid_id(&token) {
        return Err(OnlineError::Invalid("That status token does not look right. Copy it again from the website.".into()));
    }
    pending::save(app_data_dir, &Ticket { request_id: id.clone(), status_token: token })
        .map_err(|e| OnlineError::Storage(e.to_string()))?;
    Ok(RequestSent { request_id: id })
}

/// The stored request id (never the token), if a request is waiting. A damaged file counts as none.
pub fn pending_request(app_data_dir: &Path) -> Option<RequestSent> {
    pending::load(app_data_dir).ok().flatten().map(|t| RequestSent { request_id: t.request_id })
}

/// A fake `Transport` for tests: replies are handed out in order, requests are recorded.
#[cfg(test)]
pub(crate) mod fake {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::Mutex;

    pub struct Fake {
        replies: Mutex<VecDeque<Result<HttpReply, TransportError>>>,
        pub seen: Mutex<Vec<(String, String)>>,
    }

    impl Fake {
        pub fn new(replies: Vec<Result<HttpReply, TransportError>>) -> Self {
            Self { replies: Mutex::new(replies.into()), seen: Mutex::new(Vec::new()) }
        }
        pub fn json(status: u16, body: &str) -> Result<HttpReply, TransportError> {
            Ok(HttpReply { status, body: body.as_bytes().to_vec() })
        }
        pub fn calls(&self) -> usize {
            self.seen.lock().unwrap().len()
        }
    }

    impl Transport for Fake {
        async fn post_json(&self, url: &str, body: String) -> Result<HttpReply, TransportError> {
            self.seen.lock().unwrap().push((url.to_string(), body));
            self.replies.lock().unwrap().pop_front().expect("unexpected extra request")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::Fake;
    use super::*;
    use std::path::PathBuf;

    const CODE: &str = "ABCD-EFGH-JKLM-NP23";
    const BASE: &str = "https://site.test";
    const OK_BODY: &str = r#"{"request_id":"req_0123456789","status_token":"tok-ABCDEFGHIJKLMNOP"}"#;

    fn temp_dir(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("natra-online-{}-{}", tag, crate::ids::new_id()))
    }

    async fn run(fake: &Fake, dir: &Path, restaurant: &str, contact: &str) -> Result<RequestSent, OnlineError> {
        request_license(fake, BASE, dir, Ok(CODE.to_string()), restaurant, contact).await
    }

    #[tokio::test]
    async fn a_good_reply_stores_the_ticket_and_returns_only_the_id() {
        let dir = temp_dir("ok");
        let fake = Fake::new(vec![Fake::json(201, OK_BODY)]);
        let sent = run(&fake, &dir, "  Cafe   Natra ", "me@example.com").await.unwrap();
        assert_eq!(sent, RequestSent { request_id: "req_0123456789".into() });
        let stored = pending::load(&dir).unwrap().unwrap();
        assert_eq!(stored.status_token, "tok-ABCDEFGHIJKLMNOP");
        // what was sent: the right URL and the cleaned fields
        let seen = fake.seen.lock().unwrap();
        assert_eq!(seen[0].0, "https://site.test/api/license/requests");
        let body: Value = serde_json::from_str(&seen[0].1).unwrap();
        assert_eq!(body["machine_code"], CODE);
        assert_eq!(body["restaurant"], "Cafe Natra");
        assert_eq!(body["contact"], "me@example.com");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn bad_input_never_reaches_the_network() {
        let dir = temp_dir("bad");
        let fake = Fake::new(vec![]);
        let long_name = "a".repeat(101);
        let long_contact = "a".repeat(201);
        for (r, c, want) in [
            ("", "x", "restaurant name"),
            ("Cafe", "  ", "phone number or email"),
            (long_name.as_str(), "x", "too long"),
            ("Cafe", long_contact.as_str(), "too long"),
            ("Ca\u{0}fe", "x", "special characters"),
        ] {
            match run(&fake, &dir, r, c).await {
                Err(OnlineError::Invalid(m)) => assert!(m.contains(want), "{m}"),
                other => panic!("{other:?}"),
            }
        }
        assert_eq!(fake.calls(), 0);
        let bad_machine = request_license(&fake, BASE, &dir, Ok("nope".into()), "Cafe", "x").await;
        assert_eq!(bad_machine, Err(OnlineError::MachineId));
        let no_machine = request_license(&fake, BASE, &dir, Err("no id".into()), "Cafe", "x").await;
        assert_eq!(no_machine, Err(OnlineError::MachineId));
        assert_eq!(fake.calls(), 0);
        assert!(pending::load(&dir).unwrap().is_none());
    }

    #[tokio::test]
    async fn server_answers_map_to_codes_and_store_nothing() {
        let dir = temp_dir("codes");
        let cases: Vec<(Result<HttpReply, TransportError>, &str)> = vec![
            (Fake::json(429, "{}"), "rate_limited"),
            (Fake::json(400, r#"{"error":"Machine code not accepted"}"#), "refused"),
            (Fake::json(422, "not json"), "refused"),
            (Fake::json(500, "{}"), "bad_response"),
            (Fake::json(200, "not json"), "bad_response"),
            (Fake::json(200, r#"{"request_id":"short","status_token":"tok-ABCDEFGHIJKLMNOP"}"#), "bad_response"),
            (Fake::json(200, r#"{"request_id":"req_0123456789"}"#), "bad_response"),
            (Fake::json(200, r#"{"request_id":5,"status_token":"tok-ABCDEFGHIJKLMNOP"}"#), "bad_response"),
            (Err(TransportError::Offline("dns".into())), "offline"),
            (Err(TransportError::Timeout), "timeout"),
            (Err(TransportError::TooBig), "too_big"),
        ];
        for (reply, code) in cases {
            let fake = Fake::new(vec![reply]);
            let err = run(&fake, &dir, "Cafe", "x").await.unwrap_err();
            assert_eq!(err.code(), code, "{err:?}");
            assert_eq!(fake.calls(), 1);
        }
        assert!(pending::load(&dir).unwrap().is_none(), "a failed request stores nothing");
    }

    #[tokio::test]
    async fn a_redirect_is_never_followed_and_stores_nothing() {
        // No redirects are followed (transport.rs), so a 3xx is a bad reply even if its body looks like a ticket.
        let dir = temp_dir("redirect");
        for status in [301, 302, 303, 307, 308] {
            let fake = Fake::new(vec![Fake::json(status, OK_BODY)]);
            let err = run(&fake, &dir, "Cafe", "x").await.unwrap_err();
            assert_eq!(err.code(), "bad_response", "{status}");
            assert_eq!(fake.calls(), 1, "no second request for {status}");
        }
        assert!(pending::load(&dir).unwrap().is_none());
    }

    #[tokio::test]
    async fn the_request_sent_is_small_and_carries_only_the_three_facts() {
        let dir = temp_dir("small");
        let fake = Fake::new(vec![Fake::json(200, OK_BODY)]);
        run(&fake, &dir, "Cafe", "x").await.unwrap();
        let seen = fake.seen.lock().unwrap();
        assert!(seen[0].1.len() < crate::license::transport::MAX_REQUEST_BYTES / 8);
        let body: Value = serde_json::from_str(&seen[0].1).unwrap();
        let mut keys: Vec<&String> = body.as_object().unwrap().keys().collect();
        keys.sort();
        assert_eq!(keys, ["contact", "machine_code", "restaurant"]);
        assert!(seen[0].0.starts_with("https://"));
    }

    #[tokio::test]
    async fn the_refusal_keeps_a_sanitized_server_reason() {
        let dir = temp_dir("reason");
        let fake = Fake::new(vec![Fake::json(400, "{\"error\":\"Too\\nmany   pending\\u0007 requests\"}")]);
        match run(&fake, &dir, "Cafe", "x").await {
            Err(OnlineError::Refused(m)) => assert_eq!(m, "Too many pending requests"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn linking_pasted_values_stores_them_cleaned() {
        let dir = temp_dir("link");
        assert_eq!(pending_request(&dir), None);
        let sent = link_request(&dir, "  req_0123456789\n", "\ttok-ABCDEFGHIJKLMNOP ").unwrap();
        assert_eq!(sent.request_id, "req_0123456789");
        assert_eq!(pending_request(&dir), Some(sent));
        let stored = pending::load(&dir).unwrap().unwrap();
        assert_eq!(stored.status_token, "tok-ABCDEFGHIJKLMNOP");
        // a newer link replaces it
        link_request(&dir, "req_9999999999", "tok-ZZZZZZZZZZZZZZZZ").unwrap();
        assert_eq!(pending_request(&dir).unwrap().request_id, "req_9999999999");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn linking_refuses_bad_values_and_keeps_the_old_ticket() {
        let dir = temp_dir("linkbad");
        link_request(&dir, "req_0123456789", "tok-ABCDEFGHIJKLMNOP").unwrap();
        for (id, token, want) in [
            ("", "tok-ABCDEFGHIJKLMNOP", "Paste the request ID"),
            ("short", "tok-ABCDEFGHIJKLMNOP", "request ID does not look right"),
            ("req 0123456789", "tok-ABCDEFGHIJKLMNOP", "request ID does not look right"),
            ("req_0123456789", "  ", "Paste the status token"),
            ("req_0123456789", "tok one two three", "status token does not look right"),
        ] {
            match link_request(&dir, id, token) {
                Err(OnlineError::Invalid(m)) => assert!(m.contains(want), "{m}"),
                other => panic!("{other:?}"),
            }
        }
        assert_eq!(pending_request(&dir).unwrap().request_id, "req_0123456789");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn error_text_for_the_screen() {
        let text = |e: OnlineError| AppError::from(e).to_string();
        assert_eq!(text(OnlineError::Transport(TransportError::Offline("x".into()))), "validation error: license request: offline");
        assert_eq!(text(OnlineError::Invalid("Enter the restaurant name.".into())), "validation error: license request: invalid: Enter the restaurant name.");
        assert_eq!(text(OnlineError::Refused("secret server text".into())), "validation error: license request: refused");
    }

    #[test]
    fn sanitize_text_rules() {
        assert_eq!(sanitize_text("  a \n\t b\u{7} c ", 50), "a b c");
        assert_eq!(sanitize_text("abcdef", 3), "abc");
        assert_eq!(sanitize_text("", 3), "");
    }
}
