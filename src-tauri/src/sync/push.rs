//! Sending one batch and mapping the server's answer back to outbox entries (P3-12).
//!
//! `PostgresTransport::push` (in `postgres.rs`) is ONE `push_changes` call. This module turns
//! its `PushResponse` into a `PushOutcome` that says, per local `sync_queue` id, what to do
//! next. It does not touch the outbox: marking synced / failed is P3-13, retries and parking
//! are P3-14, readable rejection messages are P3-15.
//!
//! Mapping (see `docs/SYNC_PAYLOADS.md`, "Server apply rules"):
//! - `applied`  -> `synced` (the server stored it and logged it);
//! - `ignored`  -> `synced` too (`already_applied`, `older_than_server`, `already_settled`,
//!   `already_reversed`: the server has this or something newer, retrying changes nothing);
//! - `error`    -> `rejected` with the server's `code` and `message` (a rule said no);
//! - an entry the answer does not mention -> `unanswered` (stays pending, retried later).
//!
//! The answer is checked against the batch we sent: an index outside the batch, a repeated
//! index, or a `queue_id` that is not the one sent at that position means the answer cannot
//! be trusted, and the whole call is an error (nothing is marked).

use std::collections::BTreeSet;

use crate::errors::{AppError, AppResult};

use super::transport::{EntryStatus, PushBatch, PushResponse};

/// An entry the server stored or already had.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncedEntry {
    pub queue_id: i64,
    /// `true` = stored now, `false` = it was already there or older (`ignored`).
    pub applied: bool,
    /// The server's reason for an `ignored` entry (`already_applied`, ...).
    pub code: Option<String>,
}

/// An entry the server refused because of a rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RejectedEntry {
    pub queue_id: i64,
    pub table_name: String,
    pub record_id: String,
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PushOutcome {
    pub synced: Vec<SyncedEntry>,
    pub rejected: Vec<RejectedEntry>,
    /// Sent, but not mentioned in the answer: leave them pending.
    pub unanswered: Vec<i64>,
}

impl PushOutcome {
    /// Match `response` against the `batch` it answers.
    pub fn from_response(batch: &PushBatch, response: &PushResponse) -> AppResult<PushOutcome> {
        let mut seen = BTreeSet::new();
        let mut outcome = PushOutcome::default();

        for result in &response.results {
            let entry = batch.entries.get(result.index).ok_or_else(|| {
                AppError::Sync(format!(
                    "the server answered for entry {} but only {} were sent",
                    result.index,
                    batch.entries.len()
                ))
            })?;
            if !seen.insert(result.index) {
                return Err(AppError::Sync(format!(
                    "the server answered twice for entry {}",
                    result.index
                )));
            }
            let sent_id = entry.queue_id.ok_or_else(|| {
                AppError::Internal(format!("entry {} was sent without a queue id", result.index))
            })?;
            if let Some(answered) = result.queue_id {
                if answered != sent_id {
                    return Err(AppError::Sync(format!(
                        "the server's answer for entry {} belongs to queue id {answered}, not {sent_id}",
                        result.index
                    )));
                }
            }
            match result.status {
                EntryStatus::Applied => outcome.synced.push(SyncedEntry {
                    queue_id: sent_id,
                    applied: true,
                    code: None,
                }),
                EntryStatus::Ignored => outcome.synced.push(SyncedEntry {
                    queue_id: sent_id,
                    applied: false,
                    code: result.code.clone(),
                }),
                EntryStatus::Error => outcome.rejected.push(RejectedEntry {
                    queue_id: sent_id,
                    table_name: entry.table_name.clone(),
                    record_id: entry.record_id.clone(),
                    code: result.code.clone().unwrap_or_else(|| "unknown_error".into()),
                    message: result.message.clone().unwrap_or_default(),
                }),
            }
        }

        for (i, entry) in batch.entries.iter().enumerate() {
            if !seen.contains(&i) {
                if let Some(id) = entry.queue_id {
                    outcome.unanswered.push(id);
                }
            }
        }
        Ok(outcome)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::transport::{EntryResult, PushEntry};
    use serde_json::json;

    fn entry(queue_id: i64, table: &str) -> PushEntry {
        let id = format!("00000000-0000-4000-8000-{queue_id:012}");
        PushEntry {
            queue_id: Some(queue_id),
            table_name: table.into(),
            operation: "insert".into(),
            record_id: id.clone(),
            payload: json!({ "id": id }),
        }
    }

    fn batch(n: i64) -> PushBatch {
        PushBatch {
            restaurant_id: "r".into(),
            device_id: "d".into(),
            entries: (1..=n).map(|i| entry(i * 10, "waiters")).collect(),
        }
    }

    fn result(index: usize, queue_id: Option<i64>, status: EntryStatus, code: Option<&str>) -> EntryResult {
        EntryResult {
            index,
            queue_id,
            table_name: None,
            record_id: None,
            status,
            code: code.map(String::from),
            message: code.map(|c| format!("message for {c}")),
            seq: None,
        }
    }

    fn response(results: Vec<EntryResult>, n: i64) -> PushResponse {
        let errors = results.iter().filter(|r| r.status == EntryStatus::Error).count() as i64;
        PushResponse { count: n, errors, results }
    }

    #[test]
    fn applied_and_ignored_are_synced_and_errors_are_rejected() {
        let b = batch(4);
        let r = response(
            vec![
                result(0, Some(10), EntryStatus::Applied, None),
                result(1, Some(20), EntryStatus::Ignored, Some("already_applied")),
                result(2, Some(30), EntryStatus::Error, Some("month_closed")),
                result(3, Some(40), EntryStatus::Ignored, Some("older_than_server")),
            ],
            4,
        );
        let o = PushOutcome::from_response(&b, &r).unwrap();
        assert_eq!(
            o.synced,
            vec![
                SyncedEntry { queue_id: 10, applied: true, code: None },
                SyncedEntry { queue_id: 20, applied: false, code: Some("already_applied".into()) },
                SyncedEntry { queue_id: 40, applied: false, code: Some("older_than_server".into()) },
            ]
        );
        assert_eq!(o.rejected.len(), 1);
        assert_eq!(o.rejected[0].queue_id, 30);
        assert_eq!(o.rejected[0].code, "month_closed");
        assert_eq!(o.rejected[0].message, "message for month_closed");
        assert_eq!(o.rejected[0].table_name, "waiters");
        assert_eq!(o.rejected[0].record_id, b.entries[2].record_id);
        assert!(o.unanswered.is_empty());
    }

    #[test]
    fn results_in_any_order_still_map_by_index() {
        let b = batch(3);
        let r = response(
            vec![
                result(2, Some(30), EntryStatus::Applied, None),
                result(0, Some(10), EntryStatus::Applied, None),
                result(1, Some(20), EntryStatus::Applied, None),
            ],
            3,
        );
        let o = PushOutcome::from_response(&b, &r).unwrap();
        let ids: Vec<i64> = o.synced.iter().map(|s| s.queue_id).collect();
        assert_eq!(ids, vec![30, 10, 20]);
        assert!(o.unanswered.is_empty());
    }

    #[test]
    fn an_answer_without_queue_ids_maps_by_position() {
        let b = batch(2);
        let r = response(
            vec![result(0, None, EntryStatus::Applied, None), result(1, None, EntryStatus::Error, Some("invalid_value"))],
            2,
        );
        let o = PushOutcome::from_response(&b, &r).unwrap();
        assert_eq!(o.synced[0].queue_id, 10);
        assert_eq!(o.rejected[0].queue_id, 20);
    }

    #[test]
    fn entries_the_answer_skips_stay_unanswered() {
        let b = batch(4);
        let r = response(
            vec![result(0, Some(10), EntryStatus::Applied, None), result(2, Some(30), EntryStatus::Applied, None)],
            4,
        );
        let o = PushOutcome::from_response(&b, &r).unwrap();
        assert_eq!(o.unanswered, vec![20, 40]);
        assert_eq!(o.synced.len(), 2);
    }

    #[test]
    fn an_empty_answer_leaves_everything_unanswered() {
        let b = batch(2);
        let o = PushOutcome::from_response(&b, &response(vec![], 2)).unwrap();
        assert!(o.synced.is_empty() && o.rejected.is_empty());
        assert_eq!(o.unanswered, vec![10, 20]);
        // and an empty batch with an empty answer is an empty outcome
        let empty = PushBatch { restaurant_id: "r".into(), device_id: "d".into(), entries: vec![] };
        assert_eq!(PushOutcome::from_response(&empty, &response(vec![], 0)).unwrap(), PushOutcome::default());
    }

    #[test]
    fn an_answer_that_does_not_match_the_batch_is_an_error() {
        let b = batch(2);
        // index outside the batch
        let r = response(vec![result(5, Some(10), EntryStatus::Applied, None)], 2);
        assert!(matches!(PushOutcome::from_response(&b, &r), Err(AppError::Sync(m)) if m.contains("only 2")));
        // same index twice
        let r = response(
            vec![result(0, Some(10), EntryStatus::Applied, None), result(0, Some(10), EntryStatus::Applied, None)],
            2,
        );
        assert!(matches!(PushOutcome::from_response(&b, &r), Err(AppError::Sync(m)) if m.contains("twice")));
        // queue id of another entry
        let r = response(vec![result(0, Some(20), EntryStatus::Applied, None)], 2);
        assert!(matches!(PushOutcome::from_response(&b, &r), Err(AppError::Sync(m)) if m.contains("queue id")));
    }

    #[test]
    fn an_error_without_a_code_still_has_one() {
        let b = batch(1);
        let r = response(vec![result(0, Some(10), EntryStatus::Error, None)], 1);
        let o = PushOutcome::from_response(&b, &r).unwrap();
        assert_eq!(o.rejected[0].code, "unknown_error");
        assert_eq!(o.rejected[0].message, "");
    }

    #[test]
    fn a_real_server_answer_parses_and_maps() {
        let b = batch(3);
        let answer = json!({
            "ok": true, "restaurant_id": "r", "device_id": "d", "count": 3, "errors": 1,
            "results": [
                {"index": 0, "queue_id": 10, "table_name": "waiters", "record_id": "a", "status": "applied", "seq": 7},
                {"index": 1, "queue_id": 20, "table_name": "waiters", "record_id": "b", "status": "ignored", "code": "already_applied"},
                {"index": 2, "queue_id": 30, "table_name": "waiters", "record_id": "c", "status": "error",
                 "code": "unique_conflict", "message": "a live waiter with that name exists"}
            ]
        });
        let r = PushResponse::from_json(answer).unwrap();
        let o = PushOutcome::from_response(&b, &r).unwrap();
        assert_eq!((o.synced.len(), o.rejected.len(), o.unanswered.len()), (2, 1, 0));
        assert_eq!(o.rejected[0].code, "unique_conflict");
    }

    /// REAL round trip on a scratch database (needs the `postgres/` files 001-025 applied and a
    /// TLS server; use the restricted `natra_app` account). Each run uses a brand-new restaurant
    /// and device id, so it never touches existing data (it does add rows to that scratch DB).
    ///
    /// ```text
    /// set NATRA_TEST_PG_HOST=...  NATRA_TEST_PG_PORT=5432  NATRA_TEST_PG_DB=...
    /// set NATRA_TEST_PG_USER=natra_app  NATRA_TEST_PG_PASSWORD=...  NATRA_TEST_PG_CA=C:\path\ca.pem
    /// cargo test --lib sync::push -- --ignored --nocapture
    /// ```
    #[tokio::test]
    #[ignore = "needs a scratch PostgreSQL with TLS, see the doc comment"]
    async fn manual_push_round_trip_on_a_scratch_database() {
        use crate::sync::postgres::{ConnectParams, PostgresTransport};

        let var = |k: &str| std::env::var(k).unwrap_or_else(|_| panic!("set {k}"));
        let params = ConnectParams {
            host: var("NATRA_TEST_PG_HOST"),
            port: var("NATRA_TEST_PG_PORT").parse().expect("port"),
            dbname: var("NATRA_TEST_PG_DB"),
            user: var("NATRA_TEST_PG_USER"),
            password: var("NATRA_TEST_PG_PASSWORD"),
        };
        let ca = std::fs::read(var("NATRA_TEST_PG_CA")).expect("read the CA file");
        let transport = PostgresTransport::connect(&params, &ca).await.expect("connect");

        let restaurant = crate::ids::new_id();
        let device = crate::ids::new_id();
        let waiter = crate::ids::new_id();
        let waiter_json = |name: &str, updated: &str| {
            json!({
                "id": waiter, "full_name": name, "phone": null, "profile_photo": null, "is_active": 1,
                "created_at": "2026-12-09 08:00:00", "updated_at": updated,
                "restaurant_id": restaurant, "device_id": device, "deleted_at": null
            })
        };
        let entry = |queue_id: i64, id: &str, table: &str, payload: serde_json::Value| PushEntry {
            queue_id: Some(queue_id),
            table_name: table.into(),
            operation: "insert".into(),
            record_id: id.into(),
            payload,
        };
        let make = |entries: Vec<PushEntry>| PushBatch {
            restaurant_id: restaurant.clone(),
            device_id: device.clone(),
            entries,
        };

        // 1) a good waiter, plus a sale line whose sale does not exist (refused for that entry only)
        let bad_id = crate::ids::new_id();
        let bad = json!({
            "id": bad_id, "sale_id": crate::ids::new_id(), "item_id": crate::ids::new_id(),
            "item_name": "x", "item_type": "ready_made", "quantity": 1, "unit_price": 100,
            "unit_cost": 50, "line_total": 100, "line_cost": 50,
            "created_at": "2026-12-09 08:00:00", "updated_at": "2026-12-09 08:00:00",
            "restaurant_id": restaurant, "device_id": device, "deleted_at": null
        });
        let b1 = make(vec![
            entry(1, &waiter, "waiters", waiter_json("Scratch Waiter", "2026-12-09 08:00:00")),
            entry(2, &bad_id, "sale_items", bad),
        ]);
        let r1 = transport.push(&b1).await.expect("push 1");
        let o1 = PushOutcome::from_response(&b1, &r1).expect("map 1");
        assert_eq!(o1.synced, vec![SyncedEntry { queue_id: 1, applied: true, code: None }]);
        assert_eq!(o1.rejected.len(), 1, "{o1:?}");
        assert_eq!(o1.rejected[0].queue_id, 2);
        assert_eq!(o1.rejected[0].code, "unknown_sale");

        // 2) the same waiter again: a replay is ignored, not an error
        let r2 = transport.push(&b1).await.expect("push 2");
        let o2 = PushOutcome::from_response(&b1, &r2).expect("map 2");
        assert_eq!(o2.synced[0].code.as_deref(), Some("already_applied"), "{o2:?}");
        assert!(!o2.synced[0].applied);

        // 3) an older version of the waiter loses
        let b3 = make(vec![entry(3, &waiter, "waiters", waiter_json("Old Name", "2026-12-09 07:00:00"))]);
        let o3 = PushOutcome::from_response(&b3, &transport.push(&b3).await.expect("push 3")).unwrap();
        assert_eq!(o3.synced[0].code.as_deref(), Some("older_than_server"), "{o3:?}");

        // 4) an empty batch is fine and answers nothing
        let b4 = make(vec![]);
        let o4 = PushOutcome::from_response(&b4, &transport.push(&b4).await.expect("push 4")).unwrap();
        assert_eq!(o4, PushOutcome::default());

        // 5) a refused batch (device of another restaurant) is an Err with the server's code
        let stranger = PushBatch { restaurant_id: crate::ids::new_id(), ..make(vec![]) };
        let err = transport.push(&stranger).await.expect_err("foreign device");
        assert_eq!(crate::sync::transport::refusal_code(&err), Some("device_belongs_to_other_restaurant"));

        // 6) more than the server limit never leaves the client
        let many = make((0..1001).map(|i| entry(i, &crate::ids::new_id(), "waiters", json!({}))).collect());
        assert!(transport.push(&many).await.is_err());
    }
}
