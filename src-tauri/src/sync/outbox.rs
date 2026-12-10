//! Reading the next batch to push from the outbox (P3-11).
//!
//! `next_batch` only READS: it never changes `sync_queue`. Marking entries synced or failed is
//! P3-13/P3-14, after the server has answered, so a crash between reading and sending loses
//! nothing (the same entries are simply read again; the server treats a replay as
//! `already_applied`).
//!
//! Rules:
//! - Oldest first (`sync_queue.id`), because the server applies a batch in order and children
//!   (sale lines) must come after their parents (sales).
//! - Only `pending` entries; parked (`failed`) ones are not read.
//! - At most `max_entries` entries (never more than the server limit `MAX_BATCH_ENTRIES`) and
//!   about `max_bytes` of payload text. The size limit never blocks the queue: the first entry
//!   is always taken, even when it alone is bigger than the limit.
//! - An entry that cannot be turned into a push entry (no payload, payload not a JSON object)
//!   is NOT sent and does not stop the others: it comes back in `skipped` with the reason, so
//!   the caller can mark it failed (P3-13/P3-14) instead of retrying a damaged row forever.
//!   The rows that follow it are still sent in order.

use rusqlite::Connection;

use crate::errors::{AppError, AppResult};
use crate::services::settings_service;

use super::queue::{self, QueueEntry};
use super::transport::{PushBatch, PushEntry, MAX_BATCH_ENTRIES};

/// Default number of entries per push.
pub const DEFAULT_BATCH_ENTRIES: usize = 500;
/// Default size limit of one push (payload text, plus a small allowance per entry).
pub const DEFAULT_BATCH_BYTES: usize = 512 * 1024;
/// What each entry adds on top of its payload (table, ids, operation, JSON punctuation).
const ENTRY_OVERHEAD_BYTES: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BatchLimits {
    pub max_entries: usize,
    pub max_bytes: usize,
}

impl Default for BatchLimits {
    fn default() -> Self {
        BatchLimits { max_entries: DEFAULT_BATCH_ENTRIES, max_bytes: DEFAULT_BATCH_BYTES }
    }
}

impl BatchLimits {
    /// Entries clamped to 1..=server limit, bytes to at least 1.
    fn clamped(self) -> BatchLimits {
        BatchLimits {
            max_entries: self.max_entries.clamp(1, MAX_BATCH_ENTRIES),
            max_bytes: self.max_bytes.max(1),
        }
    }
}

/// An outbox entry that was read but cannot be sent as it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedEntry {
    pub queue_id: i64,
    pub reason: String,
}

/// The next batch plus what was left out because it is damaged.
#[derive(Debug, Clone, PartialEq)]
pub struct OutboxBatch {
    pub batch: PushBatch,
    pub skipped: Vec<SkippedEntry>,
    /// More pending entries exist after the last one read, so another batch is needed.
    pub has_more: bool,
}

impl OutboxBatch {
    /// Nothing to send and nothing to report.
    pub fn is_empty(&self) -> bool {
        self.batch.entries.is_empty() && self.skipped.is_empty()
    }
}

fn entry_size(entry: &QueueEntry) -> usize {
    entry.payload.as_deref().map_or(0, str::len)
        + entry.table_name.len()
        + entry.record_id.len()
        + ENTRY_OVERHEAD_BYTES
}

/// This device's restaurant and device ids (both are created on first start / first setup).
fn identity(conn: &Connection) -> AppResult<(String, String)> {
    let s = settings_service::get_settings(conn)?;
    let restaurant_id = s.restaurant_id.filter(|v| !v.is_empty()).ok_or_else(|| {
        AppError::Validation("this device has no restaurant id yet (finish the first-run setup)".into())
    })?;
    let device_id = s
        .device_id
        .filter(|v| !v.is_empty())
        .ok_or_else(|| AppError::Internal("this device has no device id".into()))?;
    Ok((restaurant_id, device_id))
}

/// Read the next batch (see the module notes). Does not modify the outbox.
pub fn next_batch(conn: &Connection, limits: BatchLimits) -> AppResult<OutboxBatch> {
    let limits = limits.clamped();
    let (restaurant_id, device_id) = identity(conn)?;

    // One extra row tells whether there is more after this read.
    let rows = queue::pending(conn, limits.max_entries as i64 + 1)?;
    let read_all = rows.len() <= limits.max_entries;

    let mut entries: Vec<PushEntry> = Vec::new();
    let mut skipped = Vec::new();
    let mut bytes = 0usize;
    let mut consumed = 0usize; // rows fully handled (sent or skipped)

    for row in rows.iter().take(limits.max_entries) {
        let size = entry_size(row);
        // The size limit stops the batch, except for its very first entry.
        if !entries.is_empty() && bytes + size > limits.max_bytes {
            break;
        }
        match PushEntry::from_queue(row) {
            Ok(entry) => {
                bytes += size;
                entries.push(entry);
            }
            Err(e) => skipped.push(SkippedEntry { queue_id: row.id, reason: e.to_string() }),
        }
        consumed += 1;
    }

    let has_more = !read_all || consumed < rows.len().min(limits.max_entries);
    Ok(OutboxBatch {
        batch: PushBatch { restaurant_id, device_id, entries },
        skipped,
        has_more,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::migrations;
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

    fn add(conn: &Connection, table: &str, text: &str) -> String {
        let id = crate::ids::new_id();
        let payload = json!({ "id": id, "name": text });
        queue::enqueue(conn, table, &id, Operation::Insert, Some(&payload)).unwrap();
        id
    }

    fn ids(b: &OutboxBatch) -> Vec<String> {
        b.batch.entries.iter().map(|e| e.record_id.clone()).collect()
    }

    #[test]
    fn empty_outbox_gives_an_empty_batch() {
        let conn = db();
        let b = next_batch(&conn, BatchLimits::default()).unwrap();
        assert!(b.is_empty() && !b.has_more);
        assert!(!b.batch.restaurant_id.is_empty() && !b.batch.device_id.is_empty());
    }

    #[test]
    fn reads_oldest_first_with_queue_ids_and_this_devices_identity() {
        let conn = db();
        let a = add(&conn, "sales", "a");
        let b = add(&conn, "sale_items", "b");
        let c = add(&conn, "waiters", "c");
        let batch = next_batch(&conn, BatchLimits::default()).unwrap();
        assert_eq!(ids(&batch), vec![a, b, c]);
        assert!(!batch.has_more && batch.skipped.is_empty());
        let queue_ids: Vec<i64> = batch.batch.entries.iter().map(|e| e.queue_id.unwrap()).collect();
        assert!(queue_ids.windows(2).all(|w| w[0] < w[1]));
        let s = settings_service::get_settings(&conn).unwrap();
        assert_eq!(batch.batch.restaurant_id, s.restaurant_id.unwrap());
        assert_eq!(batch.batch.device_id, s.device_id.unwrap());
        assert_eq!(batch.batch.entries[0].table_name, "sales");
        assert_eq!(batch.batch.entries[0].operation, "insert");
    }

    #[test]
    fn reading_does_not_change_the_outbox() {
        let conn = db();
        add(&conn, "waiters", "a");
        add(&conn, "waiters", "b");
        let first = next_batch(&conn, BatchLimits::default()).unwrap();
        let second = next_batch(&conn, BatchLimits::default()).unwrap();
        assert_eq!(first, second);
        let c = queue::counts(&conn).unwrap();
        assert_eq!((c.pending, c.synced, c.failed), (2, 0, 0));
        assert_eq!(queue::pending(&conn, 10).unwrap()[0].attempts, 0);
    }

    #[test]
    fn the_entry_limit_cuts_the_batch_and_the_rest_follows() {
        let conn = db();
        let all: Vec<String> = (0..5).map(|i| add(&conn, "waiters", &format!("w{i}"))).collect();
        let limits = BatchLimits { max_entries: 2, max_bytes: usize::MAX };
        let b1 = next_batch(&conn, limits).unwrap();
        assert_eq!(ids(&b1), all[..2].to_vec());
        assert!(b1.has_more);

        // once the first two are synced, the next read continues in order
        for e in &b1.batch.entries {
            queue::mark_synced(&conn, e.queue_id.unwrap()).unwrap();
        }
        let b2 = next_batch(&conn, limits).unwrap();
        assert_eq!(ids(&b2), all[2..4].to_vec());
        assert!(b2.has_more);
        for e in &b2.batch.entries {
            queue::mark_synced(&conn, e.queue_id.unwrap()).unwrap();
        }
        let b3 = next_batch(&conn, limits).unwrap();
        assert_eq!(ids(&b3), all[4..].to_vec());
        assert!(!b3.has_more);
    }

    #[test]
    fn exactly_the_limit_is_not_more() {
        let conn = db();
        add(&conn, "waiters", "a");
        add(&conn, "waiters", "b");
        let b = next_batch(&conn, BatchLimits { max_entries: 2, max_bytes: usize::MAX }).unwrap();
        assert_eq!(b.batch.entries.len(), 2);
        assert!(!b.has_more);
    }

    #[test]
    fn the_entry_limit_never_passes_the_server_limit_or_zero() {
        let conn = db();
        add(&conn, "waiters", "a");
        add(&conn, "waiters", "b");
        // zero is raised to one entry
        let one = next_batch(&conn, BatchLimits { max_entries: 0, max_bytes: usize::MAX }).unwrap();
        assert_eq!(one.batch.entries.len(), 1);
        assert!(one.has_more);
        // a huge request is clamped to MAX_BATCH_ENTRIES (checked through the clamp itself)
        let c = BatchLimits { max_entries: 1_000_000, max_bytes: 0 }.clamped();
        assert_eq!((c.max_entries, c.max_bytes), (MAX_BATCH_ENTRIES, 1));
        // and the batch it makes is always acceptable to `to_json`
        assert!(one.batch.to_json().is_ok());
    }

    #[test]
    fn the_size_limit_cuts_the_batch_but_always_takes_the_first_entry() {
        let conn = db();
        let big = "x".repeat(5_000);
        let a = add(&conn, "items", &big);
        let b = add(&conn, "items", &big);
        let c = add(&conn, "items", "small");

        // one entry is bigger than the limit: it is still sent alone
        let tiny = BatchLimits { max_entries: 100, max_bytes: 100 };
        let first = next_batch(&conn, tiny).unwrap();
        assert_eq!(ids(&first), vec![a.clone()]);
        assert!(first.has_more);

        // room for two big ones, not three
        let two = BatchLimits { max_entries: 100, max_bytes: 2 * (5_000 + 300) };
        let batch = next_batch(&conn, two).unwrap();
        assert_eq!(ids(&batch), vec![a, b]);
        assert!(batch.has_more);
        assert!(!ids(&batch).contains(&c));
    }

    #[test]
    fn a_damaged_entry_is_reported_and_does_not_block_the_others() {
        let conn = db();
        let a = add(&conn, "waiters", "a");
        // no payload at all, then a payload that is not an object
        let no_payload = crate::ids::new_id();
        queue::enqueue(&conn, "waiters", &no_payload, Operation::Update, None).unwrap();
        let not_object = crate::ids::new_id();
        queue::enqueue(&conn, "waiters", &not_object, Operation::Update, Some(&json!([1, 2]))).unwrap();
        let c = add(&conn, "waiters", "c");

        let b = next_batch(&conn, BatchLimits::default()).unwrap();
        assert_eq!(ids(&b), vec![a, c], "order of the good ones is kept");
        assert_eq!(b.skipped.len(), 2);
        assert!(b.skipped[0].reason.contains("no payload"), "{}", b.skipped[0].reason);
        assert!(b.skipped[1].reason.contains("not a JSON object"), "{}", b.skipped[1].reason);
        assert!(b.skipped[0].queue_id < b.skipped[1].queue_id);
        assert!(!b.has_more);
        // still untouched in the outbox
        assert_eq!(queue::counts(&conn).unwrap().pending, 4);
    }

    #[test]
    fn only_damaged_entries_give_an_empty_batch_with_skips() {
        let conn = db();
        queue::enqueue(&conn, "waiters", &crate::ids::new_id(), Operation::Update, None).unwrap();
        let b = next_batch(&conn, BatchLimits::default()).unwrap();
        assert!(b.batch.entries.is_empty());
        assert_eq!(b.skipped.len(), 1);
        assert!(!b.is_empty() && !b.has_more);
    }

    #[test]
    fn synced_and_parked_entries_are_not_read() {
        let conn = db();
        add(&conn, "waiters", "synced");
        add(&conn, "waiters", "parked");
        let keep = add(&conn, "waiters", "keep");
        let rows = queue::pending(&conn, 10).unwrap();
        queue::mark_synced(&conn, rows[0].id).unwrap();
        for _ in 0..10 {
            queue::mark_failed(&conn, rows[1].id, "bad").unwrap();
        }
        let b = next_batch(&conn, BatchLimits::default()).unwrap();
        assert_eq!(ids(&b), vec![keep]);
    }

    #[test]
    fn a_device_without_a_restaurant_id_is_refused_in_plain_words() {
        let conn = db();
        conn.execute("UPDATE settings SET restaurant_id = NULL WHERE id = 1", []).unwrap();
        match next_batch(&conn, BatchLimits::default()) {
            Err(AppError::Validation(m)) => assert!(m.contains("restaurant id"), "{m}"),
            other => panic!("expected a validation error, got {other:?}"),
        }
    }

    #[test]
    fn a_long_outbox_is_read_in_server_sized_batches_without_loss_or_repeat() {
        let conn = db();
        let all: Vec<String> = (0..2_300).map(|i| add(&conn, "waiters", &format!("w{i}"))).collect();
        let limits = BatchLimits { max_entries: 1_000_000, max_bytes: usize::MAX };
        let mut seen = Vec::new();
        let mut rounds = 0;
        loop {
            let b = next_batch(&conn, limits).unwrap();
            if b.is_empty() {
                break;
            }
            assert!(b.batch.entries.len() <= MAX_BATCH_ENTRIES);
            assert!(b.batch.to_json().is_ok());
            for e in &b.batch.entries {
                queue::mark_synced(&conn, e.queue_id.unwrap()).unwrap();
                seen.push(e.record_id.clone());
            }
            rounds += 1;
            if !b.has_more {
                break;
            }
        }
        assert_eq!(rounds, 3, "1000 + 1000 + 300");
        assert_eq!(seen, all);
    }
}
