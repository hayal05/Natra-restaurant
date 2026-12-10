//! Readable sync problems (P3-15).
//!
//! The server answers a refused entry with a short `code` and a technical `message`
//! (`month_closed`, `unknown_sale`, ...). `mark::record_push_result` stores them in
//! `sync_queue.last_error` as `"<code>: <message>"`. This module:
//!
//! - decides which refusals are PERMANENT (`kind_for`): the entry itself is wrong or the rule
//!   can never allow it, so retrying the same entry is pointless and `mark` parks it at once;
//!   everything else (`MayResolve`: a month that may be reopened, a parent row that may arrive
//!   later, a cloud database that may be updated, any unknown code) is retried up to the normal
//!   attempt limit;
//! - turns a stored error into a plain sentence the person can act on (`readable`), and
//!   `list` gives the Sync screen every entry that has a problem, parked or still retrying.
//!
//! Nothing here changes the outbox, except `queue::requeue_failed` which the command
//! `retry_failed_sync` calls when the person fixed the cause and wants parked entries tried again.

use rusqlite::Connection;
use serde::Serialize;

use crate::errors::AppResult;

/// Whether retrying the same entry can ever help.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RejectionKind {
    /// The entry is wrong or a rule forbids it for good: park immediately.
    Permanent,
    /// It may work later (reopened month, parent arrived, server upgraded): normal retries.
    MayResolve,
}

/// Codes of entries that can never be accepted as they are.
pub const PERMANENT_CODES: &[&str] = &[
    "invalid_entry",
    "invalid_value",
    "id_belongs_to_other_restaurant",
    "invalid_password_hash",
    "password_change_not_allowed",
    "reversal_window_expired",
];

pub fn kind_for(code: &str) -> RejectionKind {
    if PERMANENT_CODES.contains(&code) {
        RejectionKind::Permanent
    } else {
        RejectionKind::MayResolve
    }
}

/// Code used for a damaged outbox row that was never sent (see `mark::record_push_result`).
pub const DAMAGED_CODE: &str = "damaged_entry";

/// "a waiter", "a sale line", ... for the sentences below.
fn thing(table: &str) -> &'static str {
    match table {
        "waiters" => "waiter",
        "categories" => "category",
        "items" => "menu item",
        "raw_materials" => "raw material",
        "raw_material_purchases" => "material purchase",
        "raw_material_month_closings" => "month closing",
        "raw_material_month_closing_lines" => "month-closing line",
        "raw_material_closing_audit" => "month-closing audit entry",
        "expenses" => "expense",
        "users" => "user account",
        "sales" => "sale",
        "sale_items" => "sale line",
        "settings" => "setting",
        _ => "record",
    }
}

fn parent_of(code: &str) -> &'static str {
    match code {
        "unknown_sale" => "sale",
        "unknown_item" => "menu item",
        "unknown_waiter" => "waiter",
        "unknown_user" => "user",
        "unknown_category" => "category",
        "unknown_material" => "raw material",
        _ => "record",
    }
}

/// A plain sentence for a refusal. `server_message` is the technical text from the server; it is
/// appended only where it helps (invalid values).
pub fn readable(code: &str, table: &str, server_message: &str) -> String {
    let t = thing(table);
    let detail = server_message.trim();
    match code {
        "month_closed" => format!(
            "This {t} belongs to a month that was already closed on another device, so the cloud refused it. Reopen that month to let it sync."
        ),
        "reversal_window_expired" => format!(
            "This {t} was reversed more than 24 hours after it was made, so the cloud refused the reversal."
        ),
        "unknown_sale" | "unknown_item" | "unknown_waiter" | "unknown_user" | "unknown_category"
        | "unknown_material" => {
            let p = parent_of(code);
            format!(
                "This {t} refers to a {p} the cloud does not have. It is tried again automatically; if it stays stuck, the {p} may have been removed on another device."
            )
        }
        "unique_conflict" => format!(
            "Another {t} with the same name already exists in the cloud. Rename one of them."
        ),
        "invalid_value" | "invalid_entry" => {
            if detail.is_empty() {
                format!("The cloud refused this {t} because a value in it is not valid.")
            } else {
                format!("The cloud refused this {t} because a value in it is not valid: {detail}")
            }
        }
        "id_belongs_to_other_restaurant" => format!(
            "This {t} carries the identity of another restaurant's data, so it was not sent."
        ),
        "invalid_password_hash" | "password_change_not_allowed" => {
            "A password change on this user account was refused by the cloud.".to_string()
        }
        "not_implemented" => format!(
            "The cloud database does not accept {t} changes yet. Update the cloud database to the latest version."
        ),
        DAMAGED_CODE => format!("This {t} change is damaged on this computer and could not be sent."),
        other => format!("The cloud refused this {t} ({other})."),
    }
}

/// Split a stored `last_error` into (code, message). `"not sent: x"` is a damaged row; `"code: text"`
/// with a lowercase code is a server refusal; anything else has no code (a connection problem).
pub fn split_error(text: &str) -> (Option<String>, String) {
    if let Some(rest) = text.strip_prefix("not sent: ") {
        return (Some(DAMAGED_CODE.to_string()), rest.to_string());
    }
    if let Some((code, rest)) = text.split_once(": ") {
        let valid = !code.is_empty() && code.bytes().all(|b| b.is_ascii_lowercase() || b == b'_');
        if valid {
            return (Some(code.to_string()), rest.to_string());
        }
    }
    (None, text.to_string())
}

/// One entry that has a problem, ready for the Sync screen. Never contains the row's data.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Problem {
    pub queue_id: i64,
    pub table_name: String,
    pub record_id: String,
    pub operation: String,
    /// Parked entries are no longer retried by themselves.
    pub parked: bool,
    pub attempts: i64,
    pub code: Option<String>,
    /// The sentence to show.
    pub message: String,
    /// The stored technical text (for a support request).
    pub technical: String,
    pub created_at: String,
}

fn make_problem(
    queue_id: i64,
    table_name: String,
    record_id: String,
    operation: String,
    status: String,
    attempts: i64,
    last_error: String,
    created_at: String,
) -> Problem {
    let (code, text) = split_error(&last_error);
    let message = match &code {
        Some(c) => readable(c, &table_name, &text),
        None => format!("The last attempt could not reach the cloud: {text}"),
    };
    Problem {
        queue_id,
        table_name,
        record_id,
        operation,
        parked: status == crate::database::schema::sync_status::FAILED,
        attempts,
        code,
        message,
        technical: last_error,
        created_at,
    }
}

/// Entries that are not synced and carry an error, oldest first (at most `limit`).
pub fn list(conn: &Connection, limit: i64) -> AppResult<Vec<Problem>> {
    let mut stmt = conn.prepare(
        "SELECT id, table_name, record_id, operation, status, attempts, last_error, created_at
         FROM sync_queue
         WHERE status <> ?1 AND last_error IS NOT NULL
         ORDER BY id ASC LIMIT ?2",
    )?;
    let rows = stmt
        .query_map(rusqlite::params![crate::database::schema::sync_status::SYNCED, limit], |r| {
            Ok(make_problem(r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::migrations;
    use crate::sync::push::{PushOutcome, RejectedEntry};
    use crate::sync::queue::{self, Operation};
    use serde_json::json;

    fn db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        migrations::run(&conn).unwrap();
        conn
    }

    fn add(conn: &Connection, table: &str) -> i64 {
        let id = crate::ids::new_id();
        queue::enqueue(conn, table, &id, Operation::Insert, Some(&json!({ "id": id }))).unwrap();
        conn.query_row("SELECT max(id) FROM sync_queue", [], |r| r.get(0)).unwrap()
    }

    fn reject(conn: &Connection, id: i64, table: &str, code: &str, msg: &str) {
        let o = PushOutcome {
            rejected: vec![RejectedEntry {
                queue_id: id,
                table_name: table.into(),
                record_id: "r".into(),
                code: code.into(),
                message: msg.into(),
            }],
            ..Default::default()
        };
        crate::sync::mark::record_push_result(conn, &o, &[]).unwrap();
    }

    #[test]
    fn permanent_and_resolvable_codes() {
        for c in PERMANENT_CODES {
            assert_eq!(kind_for(c), RejectionKind::Permanent, "{c}");
        }
        for c in ["month_closed", "unknown_sale", "unknown_item", "unknown_waiter", "unknown_user",
                  "unknown_category", "unknown_material", "unique_conflict", "not_implemented",
                  "something_new", ""] {
            assert_eq!(kind_for(c), RejectionKind::MayResolve, "{c:?}");
        }
    }

    #[test]
    fn every_known_code_has_a_sentence_for_every_table_with_no_raw_codes_or_blanks() {
        let codes = ["month_closed", "reversal_window_expired", "unknown_sale", "unknown_item", "unknown_waiter",
                     "unknown_user", "unknown_category", "unknown_material", "unique_conflict", "invalid_value",
                     "invalid_entry", "id_belongs_to_other_restaurant", "invalid_password_hash",
                     "password_change_not_allowed", "not_implemented", DAMAGED_CODE, "brand_new_code"];
        let tables = ["waiters", "categories", "items", "raw_materials", "raw_material_purchases",
                      "raw_material_month_closings", "raw_material_month_closing_lines",
                      "raw_material_closing_audit", "expenses", "users", "sales", "sale_items", "settings", "other"];
        for c in codes {
            for t in tables {
                let s = readable(c, t, "");
                assert!(s.len() > 20 && s.ends_with('.'), "{c}/{t}: {s}");
                if c != "brand_new_code" {
                    assert!(!s.contains('_'), "no raw code or table name in the text: {c}/{t}: {s}");
                }
            }
        }
        assert!(readable("month_closed", "expenses", "").contains("expense"));
        assert!(readable("unknown_sale", "sale_items", "").contains("refers to a sale"));
        assert!(readable("invalid_value", "items", "price must be 0 or more").contains("price must be 0 or more"));
        assert!(readable("brand_new_code", "items", "").contains("brand_new_code"));
    }

    #[test]
    fn stored_errors_split_into_code_and_message() {
        assert_eq!(split_error("month_closed: the month is closed"), (Some("month_closed".into()), "the month is closed".into()));
        assert_eq!(split_error("not sent: has no payload"), (Some(DAMAGED_CODE.into()), "has no payload".into()));
        assert_eq!(split_error("could not connect to h:5432: timed out"), (None, "could not connect to h:5432: timed out".into()));
        assert_eq!(split_error("plain text"), (None, "plain text".into()));
        assert_eq!(split_error("Server Error: x"), (None, "Server Error: x".into()));
        assert_eq!(split_error("invalid_value: a: b"), (Some("invalid_value".into()), "a: b".into()));
    }

    #[test]
    fn a_permanent_rejection_is_parked_at_once_and_listed_with_a_sentence() {
        let conn = db();
        let id = add(&conn, "items");
        reject(&conn, id, "items", "invalid_value", "selling_price must be >= 0");
        let counts = queue::counts(&conn).unwrap();
        assert_eq!((counts.pending, counts.failed), (0, 1));

        let list = list(&conn, 50).unwrap();
        assert_eq!(list.len(), 1);
        let p = &list[0];
        assert!(p.parked && p.attempts == 1);
        assert_eq!(p.code.as_deref(), Some("invalid_value"));
        assert!(p.message.contains("menu item") && p.message.contains("selling_price must be >= 0"), "{}", p.message);
        assert_eq!(p.technical, "invalid_value: selling_price must be >= 0");
    }

    #[test]
    fn a_resolvable_rejection_keeps_retrying_and_is_listed_as_not_parked() {
        let conn = db();
        let id = add(&conn, "expenses");
        reject(&conn, id, "expenses", "month_closed", "closed");
        let l = list(&conn, 50).unwrap();
        assert_eq!(l.len(), 1);
        assert!(!l[0].parked);
        assert_eq!(queue::counts(&conn).unwrap().pending, 1);
        assert!(l[0].message.contains("Reopen that month"));
    }

    #[test]
    fn call_failures_and_damaged_rows_are_listed_too_and_clean_entries_are_not() {
        let conn = db();
        let clean = add(&conn, "waiters");
        let offline = add(&conn, "waiters");
        crate::sync::mark::record_call_failure(&conn, &[offline], "could not connect to h:1: timed out").unwrap();
        let broken = add(&conn, "sales");
        crate::sync::mark::record_push_result(
            &conn,
            &PushOutcome::default(),
            &[crate::sync::outbox::SkippedEntry { queue_id: broken, reason: "sync_queue entry has no payload".into() }],
        )
        .unwrap();
        let synced = add(&conn, "waiters");
        queue::mark_synced(&conn, synced).unwrap();

        let l = list(&conn, 50).unwrap();
        let ids: Vec<i64> = l.iter().map(|p| p.queue_id).collect();
        assert_eq!(ids, vec![offline, broken]);
        assert!(!ids.contains(&clean) && !ids.contains(&synced));
        assert_eq!(l[0].code, None);
        assert!(l[0].message.starts_with("The last attempt could not reach the cloud"), "{}", l[0].message);
        assert_eq!(l[1].code.as_deref(), Some(DAMAGED_CODE));
        assert!(l[1].message.contains("damaged"));
    }

    #[test]
    fn the_list_respects_the_limit_and_order() {
        let conn = db();
        let ids: Vec<i64> = (0..5).map(|_| add(&conn, "items")).collect();
        for id in &ids {
            reject(&conn, *id, "items", "month_closed", "x");
        }
        let l = list(&conn, 3).unwrap();
        assert_eq!(l.iter().map(|p| p.queue_id).collect::<Vec<_>>(), ids[..3].to_vec());
    }

    #[test]
    fn a_problem_serialises_without_the_row_data() {
        let conn = db();
        let id = add(&conn, "users");
        reject(&conn, id, "users", "invalid_password_hash", "bad");
        let json = serde_json::to_value(&list(&conn, 5).unwrap()).unwrap();
        let text = json.to_string();
        assert!(!text.contains("payload") && !text.contains("password_hash\":"));
        assert_eq!(json[0]["parked"], true);
        assert_eq!(json[0]["table_name"], "users");
    }

    #[test]
    fn requeue_failed_gives_parked_entries_a_fresh_start() {
        let conn = db();
        let a = add(&conn, "items");
        let b = add(&conn, "items");
        reject(&conn, a, "items", "invalid_value", "x"); // parked
        reject(&conn, b, "items", "month_closed", "y"); // still pending
        assert_eq!(queue::requeue_failed(&conn).unwrap(), 1);
        let c = queue::counts(&conn).unwrap();
        assert_eq!((c.pending, c.failed), (2, 0));
        let (attempts, err): (i64, Option<String>) = conn
            .query_row("SELECT attempts, last_error FROM sync_queue WHERE id = ?1", [a], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        assert_eq!(attempts, 0);
        assert!(err.is_some(), "the old reason stays visible until the next result");
        assert_eq!(queue::requeue_failed(&conn).unwrap(), 0);
    }
}
