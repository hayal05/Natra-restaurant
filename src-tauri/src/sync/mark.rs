//! Recording the result of a push in the outbox (P3-13).
//!
//! `record_push_result` is the only place that changes `sync_queue` after a push. It takes
//! what `outbox::next_batch` left out (`skipped`) and what `push::PushOutcome` says, and in ONE
//! local transaction (all or nothing):
//!
//! - `synced` entries (server `applied` or `ignored`) -> `queue::mark_synced`: status
//!   `synced`, `synced_at` set, `last_error` cleared;
//! - `rejected` entries (a server rule said no) -> `queue::mark_failed` with the text
//!   `"<code>: <message>"`: `attempts + 1` and `last_error` set. A refusal that can never be
//!   fixed by retrying (`problems::kind_for` = Permanent, e.g. `invalid_value`) is parked as
//!   `failed` at once; any other stays `pending` and is parked by `queue` once `MAX_ATTEMPTS`
//!   is reached;
//! - `skipped` entries (damaged rows that were never sent) -> the same `mark_failed` with
//!   the reason, so they are parked after a few cycles instead of being read forever;
//! - `unanswered` entries -> untouched: the server did not look at them, so it is not an
//!   attempt against them (they are simply read again).
//!
//! `record_call_failure` (P3-14) is for the other case, a whole call that failed: it only
//! remembers the reason in `last_error` and charges no attempt. Retry timing is `retry.rs`;
//! turning rejection codes into readable messages is P3-15.

use rusqlite::Connection;
use serde::Serialize;

use crate::errors::AppResult;

use super::outbox::SkippedEntry;
use super::problems::{kind_for, RejectionKind};
use super::push::PushOutcome;
use super::queue;

/// Longest `last_error` stored (a server message can be long).
const MAX_ERROR_CHARS: usize = 500;

/// What `record_push_result` did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub struct RecordSummary {
    /// Marked `synced`.
    pub synced: usize,
    /// Rejected by a rule: attempts + 1, still pending unless parked.
    pub rejected: usize,
    /// Damaged entries that were never sent: attempts + 1, still pending unless parked.
    pub skipped: usize,
    /// Left as they were (no answer).
    pub unanswered: usize,
    /// Of the rejected and skipped entries, how many reached the attempt limit and are now
    /// parked as `failed`.
    pub parked: usize,
}

fn limit_text(text: &str) -> String {
    if text.chars().count() <= MAX_ERROR_CHARS {
        text.to_string()
    } else {
        let cut: String = text.chars().take(MAX_ERROR_CHARS).collect();
        format!("{cut}...")
    }
}

fn is_parked(conn: &Connection, id: i64) -> AppResult<bool> {
    let status: String =
        conn.query_row("SELECT status FROM sync_queue WHERE id = ?1", [id], |r| r.get(0))?;
    Ok(status == crate::database::schema::sync_status::FAILED)
}

/// Apply a push result to the outbox. All or nothing: if any queue id is unknown the
/// transaction is rolled back and the error is returned.
pub fn record_push_result(
    conn: &Connection,
    outcome: &PushOutcome,
    skipped: &[SkippedEntry],
) -> AppResult<RecordSummary> {
    let tx = conn.unchecked_transaction()?;
    let mut summary = RecordSummary { unanswered: outcome.unanswered.len(), ..Default::default() };

    for entry in &outcome.synced {
        queue::mark_synced(&tx, entry.queue_id)?;
        summary.synced += 1;
    }
    for entry in &outcome.rejected {
        let error = limit_text(&format!("{}: {}", entry.code, entry.message));
        queue::mark_failed(&tx, entry.queue_id, &error)?;
        if kind_for(&entry.code) == RejectionKind::Permanent {
            queue::park(&tx, entry.queue_id)?;
        }
        summary.rejected += 1;
        if is_parked(&tx, entry.queue_id)? {
            summary.parked += 1;
        }
    }
    for entry in skipped {
        let error = limit_text(&format!("not sent: {}", entry.reason));
        queue::mark_failed(&tx, entry.queue_id, &error)?;
        summary.skipped += 1;
        if is_parked(&tx, entry.queue_id)? {
            summary.parked += 1;
        }
    }
    tx.commit()?;
    Ok(summary)
}

/// The whole push call failed (network, TLS, server down, refused batch): remember WHY on the
/// entries that were in it, so the sync screen can say what is wrong, but charge nothing: no
/// `attempts + 1`, status unchanged (P3-14; the entries did nothing wrong). Only `pending`
/// entries are touched. A later `mark_synced` clears the text. One transaction.
pub fn record_call_failure(conn: &Connection, queue_ids: &[i64], error: &str) -> AppResult<usize> {
    let text = limit_text(error);
    let tx = conn.unchecked_transaction()?;
    let mut changed = 0;
    for id in queue_ids {
        changed += tx.execute(
            "UPDATE sync_queue SET last_error = ?1 WHERE id = ?2 AND status = ?3",
            rusqlite::params![text, id, crate::database::schema::sync_status::PENDING],
        )?;
    }
    tx.commit()?;
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::migrations;
    use crate::services::settings_service;
    use crate::sync::outbox::{next_batch, BatchLimits};
    use crate::sync::push::{RejectedEntry, SyncedEntry};
    use crate::sync::queue::Operation;
    use serde_json::json;

    fn db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        migrations::run(&conn).unwrap();
        settings_service::ensure_device_id(&conn).unwrap();
        settings_service::ensure_restaurant_id(&conn).unwrap();
        conn
    }

    /// Add `n` valid pending entries, return their queue ids (oldest first).
    fn add(conn: &Connection, n: usize) -> Vec<i64> {
        for i in 0..n {
            let id = crate::ids::new_id();
            queue::enqueue(conn, "waiters", &id, Operation::Insert, Some(&json!({ "id": id, "n": i }))).unwrap();
        }
        queue::pending(conn, 1000).unwrap().iter().map(|e| e.id).collect()
    }

    fn synced(queue_id: i64, applied: bool) -> SyncedEntry {
        SyncedEntry { queue_id, applied, code: if applied { None } else { Some("already_applied".into()) } }
    }

    fn rejected(queue_id: i64, code: &str, message: &str) -> RejectedEntry {
        RejectedEntry {
            queue_id,
            table_name: "waiters".into(),
            record_id: "r".into(),
            code: code.into(),
            message: message.into(),
        }
    }

    fn row(conn: &Connection, id: i64) -> (String, i64, Option<String>, Option<String>) {
        conn.query_row(
            "SELECT status, attempts, last_error, synced_at FROM sync_queue WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap()
    }

    #[test]
    fn applied_and_ignored_entries_become_synced() {
        let conn = db();
        let ids = add(&conn, 2);
        let outcome = PushOutcome { synced: vec![synced(ids[0], true), synced(ids[1], false)], ..Default::default() };
        let s = record_push_result(&conn, &outcome, &[]).unwrap();
        assert_eq!((s.synced, s.rejected, s.skipped, s.unanswered, s.parked), (2, 0, 0, 0, 0));
        for id in &ids {
            let (status, attempts, err, at) = row(&conn, *id);
            assert_eq!(status, "synced");
            assert_eq!(attempts, 0);
            assert!(err.is_none() && at.is_some());
        }
        assert!(queue::pending(&conn, 10).unwrap().is_empty());
    }

    #[test]
    fn a_rejected_entry_stays_pending_with_one_more_attempt_and_the_reason() {
        let conn = db();
        let ids = add(&conn, 1);
        let outcome = PushOutcome {
            rejected: vec![rejected(ids[0], "month_closed", "the month is closed")],
            ..Default::default()
        };
        let s = record_push_result(&conn, &outcome, &[]).unwrap();
        assert_eq!((s.rejected, s.parked), (1, 0));
        let (status, attempts, err, at) = row(&conn, ids[0]);
        assert_eq!((status.as_str(), attempts), ("pending", 1));
        assert_eq!(err.as_deref(), Some("month_closed: the month is closed"));
        assert!(at.is_none());
        assert_eq!(queue::pending(&conn, 10).unwrap().len(), 1);
    }

    #[test]
    fn repeated_rejections_park_the_entry_and_the_summary_says_so() {
        let conn = db();
        let ids = add(&conn, 1);
        let outcome =
            PushOutcome { rejected: vec![rejected(ids[0], "month_closed", "bad")], ..Default::default() };
        let mut last = RecordSummary::default();
        for _ in 0..5 {
            last = record_push_result(&conn, &outcome, &[]).unwrap();
        }
        assert_eq!(last.parked, 1);
        let (status, attempts, ..) = row(&conn, ids[0]);
        assert_eq!((status.as_str(), attempts), ("failed", 5));
        assert!(queue::pending(&conn, 10).unwrap().is_empty());
        assert_eq!(queue::counts(&conn).unwrap().failed, 1);
    }

    #[test]
    fn a_later_success_clears_the_error() {
        let conn = db();
        let ids = add(&conn, 1);
        let bad = PushOutcome { rejected: vec![rejected(ids[0], "unknown_sale", "parent missing")], ..Default::default() };
        record_push_result(&conn, &bad, &[]).unwrap();
        assert!(row(&conn, ids[0]).2.is_some());
        let good = PushOutcome { synced: vec![synced(ids[0], true)], ..Default::default() };
        record_push_result(&conn, &good, &[]).unwrap();
        let (status, attempts, err, at) = row(&conn, ids[0]);
        assert_eq!(status, "synced");
        assert_eq!(attempts, 1, "the history of attempts is kept");
        assert!(err.is_none() && at.is_some());
    }

    #[test]
    fn unanswered_entries_are_left_exactly_as_they_were() {
        let conn = db();
        let ids = add(&conn, 2);
        let outcome = PushOutcome {
            synced: vec![synced(ids[0], true)],
            unanswered: vec![ids[1]],
            ..Default::default()
        };
        let s = record_push_result(&conn, &outcome, &[]).unwrap();
        assert_eq!((s.synced, s.unanswered), (1, 1));
        let (status, attempts, err, _) = row(&conn, ids[1]);
        assert_eq!((status.as_str(), attempts), ("pending", 0));
        assert!(err.is_none());
    }

    #[test]
    fn skipped_damaged_entries_are_marked_failed_with_their_reason_and_parked_in_time() {
        let conn = db();
        let id = crate::ids::new_id();
        queue::enqueue(&conn, "waiters", &id, Operation::Update, None).unwrap();
        let b = next_batch(&conn, BatchLimits::default()).unwrap();
        assert_eq!(b.skipped.len(), 1);

        let none = PushOutcome::default();
        let s = record_push_result(&conn, &none, &b.skipped).unwrap();
        assert_eq!((s.skipped, s.parked), (1, 0));
        let (status, attempts, err, _) = row(&conn, b.skipped[0].queue_id);
        assert_eq!((status.as_str(), attempts), ("pending", 1));
        assert!(err.unwrap().starts_with("not sent: "));

        for _ in 0..4 {
            record_push_result(&conn, &none, &b.skipped).unwrap();
        }
        assert!(next_batch(&conn, BatchLimits::default()).unwrap().is_empty(), "parked, no longer read");
    }

    #[test]
    fn it_is_all_or_nothing() {
        let conn = db();
        let ids = add(&conn, 2);
        let outcome = PushOutcome {
            synced: vec![synced(ids[0], true)],
            rejected: vec![rejected(ids[1], "x", "y"), rejected(999_999, "x", "unknown id")],
            ..Default::default()
        };
        assert!(record_push_result(&conn, &outcome, &[]).is_err());
        for id in &ids {
            let (status, attempts, err, at) = row(&conn, *id);
            assert_eq!((status.as_str(), attempts), ("pending", 0));
            assert!(err.is_none() && at.is_none());
        }
    }

    #[test]
    fn recording_the_same_success_twice_is_harmless() {
        let conn = db();
        let ids = add(&conn, 1);
        let outcome = PushOutcome { synced: vec![synced(ids[0], true)], ..Default::default() };
        record_push_result(&conn, &outcome, &[]).unwrap();
        record_push_result(&conn, &outcome, &[]).unwrap();
        assert_eq!(queue::counts(&conn).unwrap().synced, 1);
    }

    #[test]
    fn a_long_server_message_is_cut() {
        let conn = db();
        let ids = add(&conn, 1);
        let outcome = PushOutcome {
            rejected: vec![rejected(ids[0], "invalid_value", &"m".repeat(5_000))],
            ..Default::default()
        };
        record_push_result(&conn, &outcome, &[]).unwrap();
        let err = row(&conn, ids[0]).2.unwrap();
        assert_eq!(err.chars().count(), MAX_ERROR_CHARS + 3);
        assert!(err.starts_with("invalid_value: ") && err.ends_with("..."));
    }

    #[test]
    fn a_mixed_batch_end_to_end_with_the_outbox_reader() {
        let conn = db();
        let ids = add(&conn, 5);
        let batch = next_batch(&conn, BatchLimits::default()).unwrap();
        assert_eq!(batch.batch.entries.len(), 5);

        // server: 0 applied, 1 already there, 2 refused, 3 refused, 4 not answered
        let outcome = PushOutcome {
            synced: vec![synced(ids[0], true), synced(ids[1], false)],
            rejected: vec![rejected(ids[2], "month_closed", "closed"), rejected(ids[3], "unknown_sale", "no sale")],
            unanswered: vec![ids[4]],
        };
        let s = record_push_result(&conn, &outcome, &batch.skipped).unwrap();
        assert_eq!((s.synced, s.rejected, s.unanswered, s.parked), (2, 2, 1, 0));

        // the next read gets the three that are still pending, oldest first
        let next = next_batch(&conn, BatchLimits::default()).unwrap();
        let queue_ids: Vec<i64> = next.batch.entries.iter().map(|e| e.queue_id.unwrap()).collect();
        assert_eq!(queue_ids, vec![ids[2], ids[3], ids[4]]);
        let c = queue::counts(&conn).unwrap();
        assert_eq!((c.pending, c.synced, c.failed), (3, 2, 0));
    }

    #[test]
    fn a_failed_call_records_the_reason_without_charging_attempts() {
        let conn = db();
        let ids = add(&conn, 3);
        let n = record_push_result(&conn, &PushOutcome { synced: vec![synced(ids[2], true)], ..Default::default() }, &[]).unwrap();
        assert_eq!(n.synced, 1);

        let changed = record_call_failure(&conn, &ids, "could not connect to h:5432: timed out").unwrap();
        assert_eq!(changed, 2, "the synced one is not touched");
        for id in &ids[..2] {
            let (status, attempts, err, _) = row(&conn, *id);
            assert_eq!((status.as_str(), attempts), ("pending", 0));
            assert!(err.unwrap().contains("timed out"));
        }
        assert!(row(&conn, ids[2]).2.is_none());

        // five failed calls never park anything
        for _ in 0..5 {
            record_call_failure(&conn, &ids, "still offline").unwrap();
        }
        assert_eq!(queue::counts(&conn).unwrap().failed, 0);
        assert_eq!(row(&conn, ids[0]).1, 0);

        // the next success clears the text
        let ok = PushOutcome { synced: vec![synced(ids[0], true)], ..Default::default() };
        record_push_result(&conn, &ok, &[]).unwrap();
        assert!(row(&conn, ids[0]).2.is_none());
    }

    #[test]
    fn a_failed_call_text_is_cut_and_an_empty_list_is_fine() {
        let conn = db();
        let ids = add(&conn, 1);
        assert_eq!(record_call_failure(&conn, &[], "x").unwrap(), 0);
        record_call_failure(&conn, &ids, &"e".repeat(2_000)).unwrap();
        assert_eq!(row(&conn, ids[0]).2.unwrap().chars().count(), MAX_ERROR_CHARS + 3);
    }

    #[test]
    fn a_permanent_refusal_is_parked_on_the_first_rejection() {
        let conn = db();
        let ids = add(&conn, 2);
        let outcome = PushOutcome {
            rejected: vec![rejected(ids[0], "invalid_value", "price below zero"), rejected(ids[1], "unknown_sale", "no sale")],
            ..Default::default()
        };
        let s = record_push_result(&conn, &outcome, &[]).unwrap();
        assert_eq!((s.rejected, s.parked), (2, 1));
        let (status, attempts, err, _) = row(&conn, ids[0]);
        assert_eq!((status.as_str(), attempts), ("failed", 1));
        assert_eq!(err.as_deref(), Some("invalid_value: price below zero"));
        assert_eq!(row(&conn, ids[1]).0, "pending");
        // the parked one is no longer read, the other is
        let next = next_batch(&conn, BatchLimits::default()).unwrap();
        assert_eq!(next.batch.entries.len(), 1);
        assert_eq!(next.batch.entries[0].queue_id, Some(ids[1]));
    }
}
