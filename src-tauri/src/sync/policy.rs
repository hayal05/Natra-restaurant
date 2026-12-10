//! Who wins when the same row exists on this device and in the pulled change (P3-20).
//!
//! One rule per table, in code (`policy_for`), following docs/OFFLINE_SYNC_PLAN.md section 7 and
//! the server rules of postgres/018-021. The server has ALREADY merged and judged every change
//! it logged; these rules make this device end up with the same row, and protect what must never
//! move backwards. `decide` is pure (no database), so each rule is tested on plain values.
//!
//! - `LastWriteWins`: master data (waiters, categories, items, raw materials, users, settings,
//!   closing lines). The copy with the newer `updated_at` wins; a tie goes to the remote copy.
//! - `AppendOnly`: rows that are written once and then only soft-deleted or corrected
//!   (sale lines, purchases, expenses, the closing audit trail). A copy this device already has
//!   (same `updated_at`) is left alone, so a replayed change is a no-op; only a STRICTLY newer
//!   remote copy replaces it.
//! - `Sales` (rule-based): last-write-wins plus two sticky facts. Once a sale is settled
//!   (`is_settled`/`settled_at`) or reversed (`is_reversed`/`reversed_at`) on this device, no
//!   pulled copy can change those columns, and a pulled copy that carries a settlement or reversal
//!   this device lacks always brings it in, even when the local row is newer in other respects.
//! - `MonthClosing` (rule-based): last-write-wins, except that on an exact tie a closed month
//!   beats a draft ("closed beats open"). A reopening is a NEWER draft snapshot and wins normally.

use serde_json::{Map, Value};

use super::conflict::{self, Resolution};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Policy {
    LastWriteWins,
    AppendOnly,
    Sales,
    MonthClosing,
}

/// The rule of a synced table. Unknown tables never reach here (`apply` refuses them first);
/// they would get the safe default, last-write-wins.
pub fn policy_for(table: &str) -> Policy {
    match table {
        "sales" => Policy::Sales,
        "raw_material_month_closings" => Policy::MonthClosing,
        "sale_items" | "raw_material_purchases" | "expenses" | "raw_material_closing_audit" => Policy::AppendOnly,
        _ => Policy::LastWriteWins,
    }
}

/// What to do with a pulled copy of a row this device already has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Leave the local row exactly as it is.
    Skip,
    /// Replace the row with the remote copy, except for these columns, which keep their local value.
    Apply { keep_local: Vec<&'static str> },
    /// Leave the local row as it is, except these columns, which take the remote value.
    ApplyOnly { columns: Vec<&'static str> },
}

const SETTLEMENT: [&str; 2] = ["is_settled", "settled_at"];
const REVERSAL: [&str; 2] = ["is_reversed", "reversed_at"];

fn updated_at(row: &Map<String, Value>) -> &str {
    row.get("updated_at").and_then(Value::as_str).unwrap_or("")
}

fn flag(row: &Map<String, Value>, column: &str) -> bool {
    match row.get(column) {
        Some(Value::Number(n)) => n.as_i64().unwrap_or(0) != 0,
        Some(Value::Bool(b)) => *b,
        _ => false,
    }
}

/// `local` and `remote` are full row snapshots as JSON objects (column name -> value).
pub fn decide(table: &str, local: &Map<String, Value>, remote: &Map<String, Value>) -> Decision {
    let remote_wins = conflict::resolve(updated_at(local), updated_at(remote)) == Resolution::KeepRemote;
    match policy_for(table) {
        Policy::LastWriteWins => {
            if remote_wins { Decision::Apply { keep_local: vec![] } } else { Decision::Skip }
        }
        Policy::AppendOnly => {
            if updated_at(remote) > updated_at(local) { Decision::Apply { keep_local: vec![] } } else { Decision::Skip }
        }
        Policy::MonthClosing => {
            let tie = updated_at(local) == updated_at(remote);
            let local_closed = local.get("status").and_then(Value::as_str) == Some("closed");
            let remote_closed = remote.get("status").and_then(Value::as_str) == Some("closed");
            if tie && local_closed && !remote_closed {
                Decision::Skip
            } else if remote_wins {
                Decision::Apply { keep_local: vec![] }
            } else {
                Decision::Skip
            }
        }
        Policy::Sales => {
            // A fact the local row already has is never replaced; a fact only the remote has is never lost.
            let local_settled = flag(local, "is_settled");
            let local_reversed = flag(local, "is_reversed");
            let remote_settled = flag(remote, "is_settled");
            let remote_reversed = flag(remote, "is_reversed");
            if remote_wins {
                let mut keep: Vec<&'static str> = vec![];
                if local_settled {
                    keep.extend(SETTLEMENT);
                }
                if local_reversed {
                    keep.extend(REVERSAL);
                }
                Decision::Apply { keep_local: keep }
            } else {
                // Local row is newer: keep it, but take over a settlement/reversal it does not have yet.
                let mut take: Vec<&'static str> = vec![];
                if remote_settled && !local_settled {
                    take.extend(SETTLEMENT);
                }
                if remote_reversed && !local_reversed {
                    take.extend(REVERSAL);
                }
                if take.is_empty() { Decision::Skip } else { Decision::ApplyOnly { columns: take } }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn row(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }
    const OLD: &str = "2026-12-01 08:00:00";
    const NEW: &str = "2026-12-05 08:00:00";

    #[test]
    fn every_synced_table_has_the_documented_policy() {
        use Policy::*;
        let expected = [
            ("waiters", LastWriteWins), ("categories", LastWriteWins), ("items", LastWriteWins),
            ("raw_materials", LastWriteWins), ("users", LastWriteWins), ("settings", LastWriteWins),
            ("raw_material_month_closing_lines", LastWriteWins),
            ("sale_items", AppendOnly), ("raw_material_purchases", AppendOnly), ("expenses", AppendOnly),
            ("raw_material_closing_audit", AppendOnly),
            ("sales", Sales), ("raw_material_month_closings", MonthClosing),
        ];
        assert_eq!(expected.len(), crate::sync::SYNCABLE_TABLES.len());
        for (table, policy) in expected {
            assert!(crate::sync::SYNCABLE_TABLES.contains(&table), "{table}");
            assert_eq!(policy_for(table), policy, "{table}");
        }
    }

    #[test]
    fn last_write_wins_newer_side_wins_and_a_tie_goes_to_the_remote() {
        let apply = Decision::Apply { keep_local: vec![] };
        let (l_old, l_new) = (row(json!({"updated_at": OLD})), row(json!({"updated_at": NEW})));
        assert_eq!(decide("items", &l_old, &l_new), apply);
        assert_eq!(decide("items", &l_new, &l_old), Decision::Skip);
        assert_eq!(decide("items", &l_new, &l_new), apply);
        // a local row without a timestamp is older than anything
        assert_eq!(decide("items", &row(json!({"updated_at": null})), &l_old), apply);
    }

    #[test]
    fn append_only_replays_are_noops_and_only_a_strictly_newer_copy_replaces() {
        let apply = Decision::Apply { keep_local: vec![] };
        let (old, new) = (row(json!({"updated_at": OLD})), row(json!({"updated_at": NEW})));
        for table in ["expenses", "sale_items", "raw_material_purchases", "raw_material_closing_audit"] {
            assert_eq!(decide(table, &old, &old), Decision::Skip, "{table}: same copy again");
            assert_eq!(decide(table, &new, &old), Decision::Skip, "{table}: older copy");
            assert_eq!(decide(table, &old, &new), apply, "{table}: a real later edit / soft delete");
        }
    }

    #[test]
    fn a_closed_month_beats_a_draft_on_a_tie_but_a_newer_reopening_wins() {
        let closed = row(json!({"status": "closed", "updated_at": OLD}));
        let draft_same_time = row(json!({"status": "draft", "updated_at": OLD}));
        let draft_later = row(json!({"status": "draft", "updated_at": NEW}));
        let apply = Decision::Apply { keep_local: vec![] };
        let table = "raw_material_month_closings";
        assert_eq!(decide(table, &closed, &draft_same_time), Decision::Skip, "closed beats open on a tie");
        assert_eq!(decide(table, &draft_same_time, &closed), apply, "the closed copy wins a tie either way");
        assert_eq!(decide(table, &closed, &draft_later), apply, "a newer draft is a reopening");
        assert_eq!(decide(table, &draft_later, &closed), Decision::Skip, "older closing loses");
    }

    #[test]
    fn a_local_settlement_is_never_replaced_by_a_pulled_one() {
        let local = row(json!({"updated_at": OLD, "is_settled": 1, "settled_at": "2026-12-01 09:00:00", "is_reversed": 0, "reversed_at": null}));
        let remote = row(json!({"updated_at": NEW, "is_settled": 1, "settled_at": "2026-12-02 09:00:00", "is_reversed": 0, "reversed_at": null}));
        assert_eq!(decide("sales", &local, &remote), Decision::Apply { keep_local: vec!["is_settled", "settled_at"] });
    }

    #[test]
    fn a_local_reversal_is_never_undone_or_moved() {
        let local = row(json!({"updated_at": OLD, "is_settled": 0, "is_reversed": 1, "reversed_at": "2026-12-01 10:00:00"}));
        let undo = row(json!({"updated_at": NEW, "is_settled": 0, "is_reversed": 0, "reversed_at": null}));
        assert_eq!(decide("sales", &local, &undo), Decision::Apply { keep_local: vec!["is_reversed", "reversed_at"] });
    }

    #[test]
    fn both_sticky_facts_are_kept_together() {
        let local = row(json!({"updated_at": OLD, "is_settled": 1, "is_reversed": 1}));
        let remote = row(json!({"updated_at": NEW, "is_settled": 0, "is_reversed": 0}));
        assert_eq!(
            decide("sales", &local, &remote),
            Decision::Apply { keep_local: vec!["is_settled", "settled_at", "is_reversed", "reversed_at"] }
        );
    }

    #[test]
    fn an_unsettled_local_sale_takes_the_newer_remote_row_whole() {
        let local = row(json!({"updated_at": OLD, "is_settled": 0, "is_reversed": 0}));
        let remote = row(json!({"updated_at": NEW, "is_settled": 1, "is_reversed": 0}));
        assert_eq!(decide("sales", &local, &remote), Decision::Apply { keep_local: vec![] });
    }

    #[test]
    fn a_newer_local_sale_still_takes_over_a_settlement_or_reversal_it_lacks() {
        let local = row(json!({"updated_at": NEW, "is_settled": 0, "is_reversed": 0, "note": "edited here"}));
        let settled = row(json!({"updated_at": OLD, "is_settled": 1, "is_reversed": 0}));
        let reversed = row(json!({"updated_at": OLD, "is_settled": 0, "is_reversed": 1}));
        let plain = row(json!({"updated_at": OLD, "is_settled": 0, "is_reversed": 0}));
        assert_eq!(decide("sales", &local, &settled), Decision::ApplyOnly { columns: vec!["is_settled", "settled_at"] });
        assert_eq!(decide("sales", &local, &reversed), Decision::ApplyOnly { columns: vec!["is_reversed", "reversed_at"] });
        assert_eq!(decide("sales", &local, &plain), Decision::Skip);
    }

    #[test]
    fn a_newer_local_sale_that_is_already_settled_ignores_an_older_settled_copy() {
        let local = row(json!({"updated_at": NEW, "is_settled": 1, "is_reversed": 0}));
        let remote = row(json!({"updated_at": OLD, "is_settled": 1, "is_reversed": 0}));
        assert_eq!(decide("sales", &local, &remote), Decision::Skip);
    }
}
