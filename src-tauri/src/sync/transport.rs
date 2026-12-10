//! The boundary between the sync manager and the cloud database (P3-02).
//!
//! `SyncTransport` has exactly the three things the server offers (see
//! `postgres/012..016` and `docs/SYNC_PAYLOADS.md`):
//!   - `push`           -> `push_changes(batch jsonb)`
//!   - `pull`           -> `pull_changes(restaurant, device, since, limit, include_own)`
//!   - `schema_version` -> `schema_version()`
//! The manager only talks to this trait, so tests can use a fake and the real
//! PostgreSQL implementation (P3-04..) stays a detail. The types below are the
//! typed form of the server's JSON; the `from_json` / `to_json` helpers are pure
//! (no network) and unit-tested.
//!
//! ERRORS. A refused call (`{"ok": false, "error": <code>, "message": <text>}`) becomes
//! `AppError::Sync("<code>: <message>")`; a per-entry error is NOT an `Err`: it is an
//! `EntryResult` with status `Error`, because the rest of the batch was applied.
//! Network and TLS failures are `AppError::Sync` too (from `tokio_postgres::Error`).
//!
//! LIMITS (found in P2-27): the server accepts at most `MAX_BATCH_ENTRIES` entries per
//! push and `MAX_PULL_LIMIT` rows per pull page. `PushBatch::split` cuts a longer outbox
//! into batches; a `batch_too_large` answer is therefore a client bug, never a retry case.

use std::future::Future;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::errors::{AppError, AppResult};

use super::queue::QueueEntry;

/// Server limit of one `push_changes` call.
pub const MAX_BATCH_ENTRIES: usize = 1000;
/// Server limit of one `pull_changes` page (`invalid_limit` outside 1..=1000).
pub const MAX_PULL_LIMIT: u32 = 1000;

// ---------------------------------------------------------------- push

/// One outbox entry in the shape `push_changes` expects.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PushEntry {
    /// Local `sync_queue.id`; the server echoes it so the client can mark exactly this entry.
    pub queue_id: Option<i64>,
    pub table_name: String,
    /// `insert`, `update` or `delete`.
    pub operation: String,
    pub record_id: String,
    /// Full row snapshot (a JSON object; for `delete` it carries `deleted_at`).
    pub payload: Value,
}

impl PushEntry {
    /// Convert a queue row. A missing or unparsable payload is a local data problem and
    /// is reported, never sent (the server would answer `invalid_entry`).
    pub fn from_queue(entry: &QueueEntry) -> AppResult<PushEntry> {
        let text = entry.payload.as_deref().ok_or_else(|| {
            AppError::Internal(format!("sync_queue entry {} has no payload", entry.id))
        })?;
        let payload: Value = serde_json::from_str(text).map_err(|e| {
            AppError::Internal(format!("sync_queue entry {} has an invalid payload: {e}", entry.id))
        })?;
        if !payload.is_object() {
            return Err(AppError::Internal(format!(
                "sync_queue entry {} payload is not a JSON object",
                entry.id
            )));
        }
        Ok(PushEntry {
            queue_id: Some(entry.id),
            table_name: entry.table_name.clone(),
            operation: entry.operation.as_str().to_string(),
            record_id: entry.record_id.clone(),
            payload,
        })
    }
}

/// One `push_changes` call: who is pushing and at most `MAX_BATCH_ENTRIES` entries.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PushBatch {
    pub restaurant_id: String,
    pub device_id: String,
    pub entries: Vec<PushEntry>,
}

impl PushBatch {
    /// Cut `entries` into batches of at most `MAX_BATCH_ENTRIES`, keeping their order
    /// (the server applies them in order). No entries -> no batches.
    pub fn split(restaurant_id: &str, device_id: &str, entries: Vec<PushEntry>) -> Vec<PushBatch> {
        entries
            .chunks(MAX_BATCH_ENTRIES)
            .map(|chunk| PushBatch {
                restaurant_id: restaurant_id.to_string(),
                device_id: device_id.to_string(),
                entries: chunk.to_vec(),
            })
            .collect()
    }

    /// The jsonb argument of `push_changes`.
    pub fn to_json(&self) -> AppResult<Value> {
        if self.entries.len() > MAX_BATCH_ENTRIES {
            return Err(AppError::Internal(format!(
                "a push batch holds at most {MAX_BATCH_ENTRIES} entries, got {}",
                self.entries.len()
            )));
        }
        serde_json::to_value(self)
            .map_err(|e| AppError::Internal(format!("could not build the push batch: {e}")))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EntryStatus {
    /// Stored (and logged for the other devices).
    Applied,
    /// Not an error: the server already has this (`already_applied`) or something newer
    /// (`older_than_server`), or a sticky rule kept the stored value. Safe to mark synced.
    Ignored,
    /// Refused by a rule; see `code` / `message`. Never retried unchanged.
    Error,
}

/// The server's answer for one pushed entry.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct EntryResult {
    /// Position in the pushed batch (0-based).
    pub index: usize,
    pub queue_id: Option<i64>,
    pub table_name: Option<String>,
    pub record_id: Option<String>,
    pub status: EntryStatus,
    #[serde(default)]
    pub code: Option<String>,
    #[serde(default)]
    pub message: Option<String>,
    /// change_log position, only for `Applied`.
    #[serde(default)]
    pub seq: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct PushResponse {
    /// Entries in the batch.
    pub count: i64,
    /// How many of them are `Error`.
    pub errors: i64,
    pub results: Vec<EntryResult>,
}

impl PushResponse {
    /// Parse the jsonb returned by `push_changes`.
    pub fn from_json(value: Value) -> AppResult<PushResponse> {
        check_ok(&value)?;
        let response: PushResponse = serde_json::from_value(value)
            .map_err(|e| AppError::Sync(format!("unexpected answer to push: {e}")))?;
        Ok(response)
    }
}

// ---------------------------------------------------------------- pull

/// One change from the server's log.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct PullChange {
    pub seq: i64,
    pub table_name: String,
    pub record_id: String,
    /// `insert`, `update` or `delete` (a delete means "mark deleted").
    pub op: String,
    /// Full row snapshot, with `restaurant_id` and `device_id` stamped by the server.
    pub payload: Value,
    #[serde(default)]
    pub device_id: Option<String>,
    #[serde(default)]
    pub created_at: Option<String>,
}

/// One page of `pull_changes`. KEEP READING while `has_more` is true, starting at
/// `next_cursor`, even when `changes` is empty (own changes are scanned but skipped).
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct PullPage {
    pub next_cursor: i64,
    pub has_more: bool,
    pub latest_seq: i64,
    pub count: i64,
    pub changes: Vec<PullChange>,
}

impl PullPage {
    /// Parse the jsonb returned by `pull_changes`.
    pub fn from_json(value: Value) -> AppResult<PullPage> {
        check_ok(&value)?;
        serde_json::from_value(value)
            .map_err(|e| AppError::Sync(format!("unexpected answer to pull: {e}")))
    }
}

/// The answer of `compact_change_log` (P5-10b/c): how many old log rows the server removed.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct CompactResult {
    /// Highest `seq` every recently seen device has pulled (0 = nothing could be removed yet).
    pub cutoff_seq: i64,
    pub deleted: i64,
    /// The per-call cap was reached: another call would remove more.
    pub has_more: bool,
    pub rows_left: i64,
}

impl CompactResult {
    pub fn from_json(value: Value) -> AppResult<CompactResult> {
        check_ok(&value)?;
        serde_json::from_value(value)
            .map_err(|e| AppError::Sync(format!("unexpected answer to compact_change_log: {e}")))
    }
}

/// The answer of `storage_usage` (P5-11): how big the cloud database is. Whole-database numbers,
/// no business data (see `postgres/027_storage_usage.sql`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct StorageUsage {
    /// `pg_database_size`: everything in the database.
    pub database_bytes: i64,
    /// The `change_log` table with its indexes (part of `database_bytes`; compaction shrinks it).
    pub change_log_bytes: i64,
}

impl StorageUsage {
    pub fn from_json(value: Value) -> AppResult<StorageUsage> {
        check_ok(&value)?;
        let usage: StorageUsage = serde_json::from_value(value)
            .map_err(|e| AppError::Sync(format!("unexpected answer to storage_usage: {e}")))?;
        if usage.database_bytes < 0 || usage.change_log_bytes < 0 {
            return Err(AppError::Sync("unexpected answer to storage_usage: a negative size".into()));
        }
        Ok(usage)
    }
}

/// What the cloud says about THIS app's license id (P4-32; `postgres/025_license_status.sql`). Advisory: only
/// `Revoked` ever changes anything in the app; the other answers (and every error) leave the signed key
/// in charge, so an unreachable or confused server can never lock a restaurant out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LicenseStanding {
    Active,
    /// The server's clock says the license ended. The app already judges expiry from its own signed key.
    Expired,
    Revoked,
    /// The server has no such license id (for example a key issued by hand). Never a reason to lock.
    Unknown,
}

impl LicenseStanding {
    /// Read the answer of `license_status(<id>)`. It must be about the id that was asked, and `Revoked` needs
    /// both `status = "revoked"` and `revoked = true`: an answer that disagrees with itself is an error, not a
    /// lock. Anything unexpected is an `Err`, which the caller treats as "no news".
    pub fn from_json(value: Value, expected_id: &str) -> AppResult<LicenseStanding> {
        check_ok(&value)?;
        let bad = |why: &str| AppError::Sync(format!("unexpected answer to license_status: {why}"));
        let id = value.get("license_id").and_then(Value::as_str).ok_or_else(|| bad("no license_id"))?;
        if !id.eq_ignore_ascii_case(expected_id) {
            return Err(bad("it is about another license"));
        }
        let status = value.get("status").and_then(Value::as_str).ok_or_else(|| bad("no status"))?;
        match status {
            "active" => Ok(LicenseStanding::Active),
            "expired" => Ok(LicenseStanding::Expired),
            "unknown" => Ok(LicenseStanding::Unknown),
            "revoked" if value.get("revoked").and_then(Value::as_bool) == Some(true) => Ok(LicenseStanding::Revoked),
            "revoked" => Err(bad("status revoked without the revoked flag")),
            _ => Err(bad("a status this version does not know")),
        }
    }
}

/// `{"ok": false, "error", "message"}` -> `AppError::Sync("<error>: <message>")`.
fn check_ok(value: &Value) -> AppResult<()> {
    match value.get("ok").and_then(Value::as_bool) {
        Some(true) => Ok(()),
        Some(false) => {
            let code = value.get("error").and_then(Value::as_str).unwrap_or("unknown_error");
            let message = value.get("message").and_then(Value::as_str).unwrap_or("");
            Err(AppError::Sync(format!("{code}: {message}")))
        }
        None => Err(AppError::Sync("the server answer has no `ok` field".into())),
    }
}

/// The error code of a refused call (`batch_too_large`, `device_belongs_to_other_restaurant`, ...),
/// if `err` is one. Lets the manager react to a specific refusal without parsing text elsewhere.
pub fn refusal_code(err: &AppError) -> Option<&str> {
    match err {
        AppError::Sync(text) => {
            let code = text.split(':').next()?;
            let valid = !code.is_empty() && code.bytes().all(|b| b.is_ascii_lowercase() || b == b'_');
            if valid && text.contains(": ") { Some(code) } else { None }
        }
        _ => None,
    }
}

// ---------------------------------------------------------------- the trait

/// What the sync manager needs from the cloud. A transport is bound to one restaurant and
/// one device (`PushBatch` still names them, the server checks both).
///
/// The methods return `impl Future + Send` (not `async fn`) so a generic caller can run
/// them on Tauri's multi-threaded runtime; an implementation may still be written as
/// `async fn`. Needs Rust 1.75+.
pub trait SyncTransport {
    /// Send one batch (at most `MAX_BATCH_ENTRIES`). `Err` = nothing usable came back
    /// (network, TLS, refused batch); per-entry rule errors are inside `Ok`.
    fn push(&self, batch: &PushBatch) -> impl Future<Output = AppResult<PushResponse>> + Send;

    /// One page after `since` (a `seq`, 0 for a new device), `limit` in 1..=`MAX_PULL_LIMIT`.
    /// `include_own = true` also returns this device's own changes: needed to receive the
    /// merged row of an entry this device pushed (finding of P2-26).
    fn pull(
        &self,
        since: i64,
        limit: u32,
        include_own: bool,
    ) -> impl Future<Output = AppResult<PullPage>> + Send;

    /// Highest applied `postgres/NNN_*.sql` number. The client refuses to sync when it is
    /// lower than what the app needs.
    fn schema_version(&self) -> impl Future<Output = AppResult<i32>> + Send;

    /// Ask the server to drop old, superseded change-log rows (P5-10c; `postgres/026`).
    /// Housekeeping only: nothing in a sync cycle depends on it. The default says "not
    /// available", so a transport that cannot do it (every test fake) needs no code.
    fn compact_change_log(
        &self,
        _keep_days: i32,
        _max_rows: i32,
    ) -> impl Future<Output = AppResult<CompactResult>> + Send {
        async { Err(AppError::Sync("the cloud database cannot compact its change log through this connection".into())) }
    }

    /// How big the cloud database is (P5-11; `postgres/027`). Used only for the storage warning:
    /// nothing in a sync cycle depends on it. Same default as above for transports without it.
    fn storage_usage(&self) -> impl Future<Output = AppResult<StorageUsage>> + Send {
        async { Err(AppError::Sync("the cloud database cannot report its size through this connection".into())) }
    }

    /// What the cloud says about one license id (P4-32; `postgres/025`). Used only by the optional revocation
    /// check after a clean cycle; nothing in a sync cycle depends on it. Same default as above.
    fn license_status(&self, _license_id: &str) -> impl Future<Output = AppResult<LicenseStanding>> + Send {
        async { Err(AppError::Sync("the cloud database cannot check licenses through this connection".into())) }
    }
}

// ---------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::queue::Operation;
    use serde_json::json;

    fn queue_entry(id: i64, payload: Option<&str>, op: Operation) -> QueueEntry {
        QueueEntry {
            id,
            table_name: "expenses".into(),
            record_id: "e0000000-0000-4000-8000-000000000001".into(),
            operation: op,
            payload: payload.map(str::to_string),
            status: "pending".into(),
            attempts: 0,
            last_error: None,
            created_at: "2026-12-08 09:00:00".into(),
            synced_at: None,
        }
    }

    fn entry(n: usize) -> PushEntry {
        PushEntry {
            queue_id: Some(n as i64),
            table_name: "expenses".into(),
            operation: "insert".into(),
            record_id: format!("e0000000-0000-4000-8000-{n:012}"),
            payload: json!({"id": format!("e0000000-0000-4000-8000-{n:012}"), "amount": 100}),
        }
    }

    #[test]
    fn from_queue_converts_and_rejects_bad_payloads() {
        let e = PushEntry::from_queue(&queue_entry(7, Some(r#"{"id":"x","amount":5}"#), Operation::Update)).unwrap();
        assert_eq!(e.queue_id, Some(7));
        assert_eq!(e.operation, "update");
        assert_eq!(e.payload["amount"], 5);
        assert!(PushEntry::from_queue(&queue_entry(8, None, Operation::Insert)).is_err());
        assert!(PushEntry::from_queue(&queue_entry(9, Some("not json"), Operation::Insert)).is_err());
        assert!(PushEntry::from_queue(&queue_entry(10, Some("[1,2]"), Operation::Insert)).is_err());
    }

    #[test]
    fn split_keeps_order_and_respects_the_server_limit() {
        assert!(PushBatch::split("r", "d", vec![]).is_empty());
        let batches = PushBatch::split("r", "d", (1..=2500).map(entry).collect());
        assert_eq!(batches.iter().map(|b| b.entries.len()).collect::<Vec<_>>(), vec![1000, 1000, 500]);
        assert_eq!(batches[1].entries[0].queue_id, Some(1001));
        assert!(batches.iter().all(|b| b.restaurant_id == "r" && b.device_id == "d"));
    }

    #[test]
    fn to_json_has_the_shape_push_changes_expects() {
        let batch = PushBatch { restaurant_id: "r".into(), device_id: "d".into(), entries: vec![entry(1)] };
        let v = batch.to_json().unwrap();
        assert_eq!(v["restaurant_id"], "r");
        assert_eq!(v["device_id"], "d");
        let e = &v["entries"][0];
        assert_eq!(e["queue_id"], 1);
        assert_eq!(e["table_name"], "expenses");
        assert_eq!(e["operation"], "insert");
        assert_eq!(e["payload"]["amount"], 100);
        let too_big = PushBatch { restaurant_id: "r".into(), device_id: "d".into(), entries: (1..=1001).map(entry).collect() };
        assert!(too_big.to_json().is_err());
    }

    #[test]
    fn push_response_parses_applied_ignored_and_error() {
        let v = json!({"ok": true, "restaurant_id": "r", "device_id": "d", "count": 3, "errors": 1, "results": [
            {"index": 0, "queue_id": 11, "table_name": "expenses", "record_id": "a", "status": "applied", "seq": 42},
            {"index": 1, "queue_id": 12, "table_name": "expenses", "record_id": "b", "status": "ignored", "code": "already_applied", "message": "replay"},
            {"index": 2, "queue_id": null, "table_name": "sales", "record_id": "c", "status": "error", "code": "month_closed", "message": "the month is closed"}]});
        let r = PushResponse::from_json(v).unwrap();
        assert_eq!((r.count, r.errors, r.results.len()), (3, 1, 3));
        assert_eq!(r.results[0].status, EntryStatus::Applied);
        assert_eq!(r.results[0].seq, Some(42));
        assert_eq!(r.results[1].status, EntryStatus::Ignored);
        assert_eq!(r.results[1].code.as_deref(), Some("already_applied"));
        assert_eq!(r.results[2].status, EntryStatus::Error);
        assert_eq!(r.results[2].queue_id, None);
        assert_eq!(r.results[2].code.as_deref(), Some("month_closed"));
    }

    #[test]
    fn compact_result_parses_the_server_answer_and_refusals() {
        let ok = CompactResult::from_json(json!({"ok": true, "restaurant_id": "r", "cutoff_seq": 90, "keep_days": 30,
            "deleted": 12, "has_more": false, "rows_left": 40})).unwrap();
        assert_eq!(ok, CompactResult { cutoff_seq: 90, deleted: 12, has_more: false, rows_left: 40 });
        let refused = CompactResult::from_json(json!({"ok": false, "error": "unknown_device", "message": "not synced yet"})).unwrap_err();
        assert_eq!(refusal_code(&refused), Some("unknown_device"));
        assert!(CompactResult::from_json(json!({"ok": true, "deleted": 1})).is_err(), "missing fields are an error");
        assert!(CompactResult::from_json(json!({"deleted": 1})).is_err(), "no ok field");
    }

    #[test]
    fn storage_usage_answers_are_parsed_and_checked() {
        let ok = StorageUsage::from_json(json!({"ok": true, "database_bytes": 123_456_789_012_i64, "change_log_bytes": 4_096,
                                                 "server_time": "2026-12-10T08:00:00Z"})).unwrap();
        assert_eq!(ok, StorageUsage { database_bytes: 123_456_789_012, change_log_bytes: 4_096 });
        let refused = StorageUsage::from_json(json!({"ok": false, "error": "boom", "message": "no"})).unwrap_err();
        assert_eq!(refusal_code(&refused), Some("boom"));
        assert!(StorageUsage::from_json(json!({"ok": true, "database_bytes": 1})).is_err(), "missing field");
        assert!(StorageUsage::from_json(json!({"ok": true, "database_bytes": "big", "change_log_bytes": 1})).is_err(), "not a number");
        assert!(StorageUsage::from_json(json!({"ok": true, "database_bytes": -1, "change_log_bytes": 1})).is_err(), "negative size");
        assert!(StorageUsage::from_json(json!({"database_bytes": 1, "change_log_bytes": 1})).is_err(), "no ok field");
    }

    const LID: &str = "11111111-2222-4333-8444-555555555555";

    fn standing(status: &str, revoked: Value) -> Value {
        json!({"ok": true, "license_id": LID, "found": true, "status": status, "revoked": revoked,
               "revoked_at": null, "expires_at": null, "server_time": "2026-12-10T08:00:00Z"})
    }

    #[test]
    fn license_status_answers_are_read_strictly() {
        assert_eq!(LicenseStanding::from_json(standing("active", json!(false)), LID).unwrap(), LicenseStanding::Active);
        assert_eq!(LicenseStanding::from_json(standing("expired", json!(false)), LID).unwrap(), LicenseStanding::Expired);
        assert_eq!(LicenseStanding::from_json(standing("revoked", json!(true)), LID).unwrap(), LicenseStanding::Revoked);
        // An unknown id answers revoked = null and found = false.
        let unknown = json!({"ok": true, "license_id": LID, "found": false, "status": "unknown", "revoked": null});
        assert_eq!(LicenseStanding::from_json(unknown, LID).unwrap(), LicenseStanding::Unknown);
        // The id may come back in other letter case.
        assert!(LicenseStanding::from_json(standing("active", json!(false)), &LID.to_uppercase()).is_ok());
    }

    #[test]
    fn license_status_answers_that_do_not_add_up_are_errors_never_a_revocation() {
        // Disagreeing with itself.
        assert!(LicenseStanding::from_json(standing("revoked", json!(false)), LID).is_err());
        assert!(LicenseStanding::from_json(standing("revoked", Value::Null), LID).is_err());
        // About another license, a status we do not know, missing pieces, a refusal, no ok field.
        assert!(LicenseStanding::from_json(standing("active", json!(false)), "99999999-2222-4333-8444-555555555555").is_err());
        assert!(LicenseStanding::from_json(standing("suspended", json!(false)), LID).is_err());
        assert!(LicenseStanding::from_json(json!({"ok": true, "license_id": LID}), LID).is_err());
        assert!(LicenseStanding::from_json(json!({"ok": true, "status": "revoked", "revoked": true}), LID).is_err());
        let refused = LicenseStanding::from_json(json!({"ok": false, "error": "invalid_license_id", "message": ""}), LID).unwrap_err();
        assert_eq!(refusal_code(&refused), Some("invalid_license_id"));
        assert!(LicenseStanding::from_json(json!({"license_id": LID, "status": "revoked", "revoked": true}), LID).is_err());
    }

    #[test]
    fn a_refused_call_becomes_a_sync_error_with_its_code() {
        let v = json!({"ok": false, "error": "batch_too_large", "message": "at most 1000 entries per batch"});
        let err = PushResponse::from_json(v).unwrap_err();
        assert_eq!(err.to_string(), "sync error: batch_too_large: at most 1000 entries per batch");
        assert_eq!(refusal_code(&err), Some("batch_too_large"));
        assert_eq!(refusal_code(&AppError::Sync("connection refused".into())), None);
        assert_eq!(refusal_code(&AppError::Internal("x: y".into())), None);
        assert!(PullPage::from_json(json!({"hello": 1})).is_err());
    }

    #[test]
    fn pull_page_parses_changes_and_an_empty_page() {
        let v = json!({"ok": true, "next_cursor": 9, "has_more": true, "latest_seq": 20, "count": 1, "changes": [
            {"seq": 9, "table_name": "waiters", "record_id": "w", "op": "insert", "payload": {"id": "w", "full_name": "Abel"},
             "device_id": "d", "created_at": "2026-12-08T09:00:00+00:00"}]});
        let p = PullPage::from_json(v).unwrap();
        assert_eq!((p.next_cursor, p.has_more, p.latest_seq), (9, true, 20));
        assert_eq!(p.changes[0].payload["full_name"], "Abel");
        let empty = PullPage::from_json(json!({"ok": true, "next_cursor": 9, "has_more": false, "latest_seq": 9, "count": 0, "changes": []})).unwrap();
        assert!(empty.changes.is_empty() && !empty.has_more);
    }

    /// A transport that proves the trait can be implemented with plain `async fn` and used generically.
    struct Fake;
    impl SyncTransport for Fake {
        async fn push(&self, batch: &PushBatch) -> AppResult<PushResponse> {
            Ok(PushResponse { count: batch.entries.len() as i64, errors: 0, results: vec![] })
        }
        async fn pull(&self, since: i64, _limit: u32, _include_own: bool) -> AppResult<PullPage> {
            Ok(PullPage { next_cursor: since, has_more: false, latest_seq: since, count: 0, changes: vec![] })
        }
        async fn schema_version(&self) -> AppResult<i32> {
            Ok(25)
        }
    }

    async fn drain<T: SyncTransport>(t: &T) -> AppResult<(i32, i64)> {
        let version = t.schema_version().await?;
        let page = t.pull(5, 500, false).await?;
        Ok((version, page.next_cursor))
    }

    #[tokio::test]
    async fn the_trait_works_with_a_fake_transport() {
        assert_eq!(drain(&Fake).await.unwrap(), (25, 5));
        let batch = PushBatch { restaurant_id: "r".into(), device_id: "d".into(), entries: vec![entry(1)] };
        assert_eq!(Fake.push(&batch).await.unwrap().count, 1);
    }
}
