//! Fetch the server's changes after a cursor, page by page (P3-17).
//!
//! `fetch_since` calls `SyncTransport::pull` repeatedly: start at `since`, ask for `limit`
//! rows, continue from each page's `next_cursor` while `has_more` is true, and return ALL the
//! changes in order together with the cursor to store once they are applied.
//!
//! It only READS. It does not apply anything (P3-18) and does not move the stored cursor
//! (P3-21: that happens after the local transaction commits), so a failure at any page loses
//! nothing: the next cycle starts again from the stored cursor.
//!
//! The server answer is checked, not trusted blindly, because a silent bug here would either
//! loop forever or skip changes:
//! - a page that says `has_more` but does not move the cursor forward is an error (no endless loop);
//! - `next_cursor` never goes backwards;
//! - every change has a `seq` above the cursor the page was requested with, and the changes are
//!   in strictly increasing `seq` order across all pages.
//! An empty page with `has_more = true` is NORMAL (a page made only of this device's own,
//! skipped changes) and is simply followed.

use crate::errors::{AppError, AppResult};

use super::transport::{PullChange, SyncTransport, MAX_PULL_LIMIT};

/// Rows asked per page. Well under the server limit (`MAX_PULL_LIMIT`) so one answer stays small.
pub const DEFAULT_PAGE_SIZE: u32 = 500;

/// Safety stop: at `DEFAULT_PAGE_SIZE` this is five million changes in one cycle. Reaching it
/// means something is wrong (or the device is hopelessly behind); the cycle stops with an error
/// and the next one continues from the stored cursor.
pub const MAX_PAGES: usize = 10_000;

/// What one `fetch_since` returned.
#[derive(Debug, Clone, PartialEq)]
pub struct Fetched {
    /// Every change after `since`, in increasing `seq` order.
    pub changes: Vec<PullChange>,
    /// Store this as the new cursor AFTER the changes are applied (equals `since` when the
    /// server had nothing new).
    pub next_cursor: i64,
    /// Highest `seq` the server has for this restaurant when the last page was read.
    pub latest_seq: i64,
    /// How many server calls it took.
    pub pages: usize,
}

/// The request rules, shared with `PostgresTransport::pull` so they fail before the network.
pub(crate) fn check_page_request(since: i64, limit: u32) -> AppResult<()> {
    if since < 0 {
        return Err(AppError::Validation("the sync cursor cannot be negative".into()));
    }
    if limit == 0 || limit > MAX_PULL_LIMIT {
        return Err(AppError::Validation(format!("a pull page holds 1 to {MAX_PULL_LIMIT} rows, asked for {limit}")));
    }
    Ok(())
}

/// Read every page after `since`. See the module notes. `limit` is clamped to the server range.
pub async fn fetch_since<T: SyncTransport>(
    transport: &T,
    since: i64,
    limit: u32,
    include_own: bool,
) -> AppResult<Fetched> {
    let limit = limit.clamp(1, MAX_PULL_LIMIT);
    check_page_request(since, limit)?;

    let mut cursor = since;
    let mut last_seq = since;
    let mut changes: Vec<PullChange> = Vec::new();
    let mut latest_seq = since;
    let mut pages = 0usize;

    loop {
        if pages >= MAX_PAGES {
            return Err(AppError::Sync(format!(
                "pull stopped after {MAX_PAGES} pages; it continues from the saved cursor in the next cycle"
            )));
        }
        let page = transport.pull(cursor, limit, include_own).await?;
        pages += 1;

        if page.next_cursor < cursor {
            return Err(AppError::Sync(format!(
                "the server moved the cursor backwards ({} -> {})",
                cursor, page.next_cursor
            )));
        }
        for change in &page.changes {
            if change.seq <= last_seq {
                return Err(AppError::Sync(format!(
                    "the server sent change {} out of order (after {})",
                    change.seq, last_seq
                )));
            }
            if change.seq > page.next_cursor {
                return Err(AppError::Sync(format!(
                    "the server sent change {} beyond the page's cursor {}",
                    change.seq, page.next_cursor
                )));
            }
            last_seq = change.seq;
        }
        if page.has_more && page.next_cursor == cursor {
            return Err(AppError::Sync("the server reports more changes but did not move the cursor".into()));
        }

        cursor = page.next_cursor;
        latest_seq = page.latest_seq;
        changes.extend(page.changes);
        if !page.has_more {
            break;
        }
    }

    Ok(Fetched { changes, next_cursor: cursor, latest_seq, pages })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::transport::{PullPage, PushBatch, PushResponse};
    use serde_json::json;
    use std::sync::Mutex;

    fn change(seq: i64) -> PullChange {
        PullChange {
            seq,
            table_name: "waiters".into(),
            record_id: format!("w{seq}"),
            op: "insert".into(),
            payload: json!({"id": format!("w{seq}")}),
            device_id: Some("other".into()),
            created_at: None,
        }
    }

    /// A server log of `total` changes (seq 1..=total) that behaves like `pull_changes`:
    /// pages are the next `limit` rows after `since`; rows from `own` seqs are skipped unless
    /// `include_own`, but still advance the cursor. Records every request it receives.
    struct FakeServer {
        total: i64,
        own: Vec<i64>,
        calls: Mutex<Vec<(i64, u32, bool)>>,
    }
    impl FakeServer {
        fn new(total: i64) -> Self {
            FakeServer { total, own: vec![], calls: Mutex::new(vec![]) }
        }
    }
    impl SyncTransport for FakeServer {
        async fn push(&self, b: &PushBatch) -> AppResult<PushResponse> {
            Ok(PushResponse { count: b.entries.len() as i64, errors: 0, results: vec![] })
        }
        async fn pull(&self, since: i64, limit: u32, include_own: bool) -> AppResult<PullPage> {
            self.calls.lock().unwrap().push((since, limit, include_own));
            let end = (since + limit as i64).min(self.total);
            let scanned: Vec<i64> = ((since + 1)..=end).collect();
            let changes = scanned
                .iter()
                .filter(|s| include_own || !self.own.contains(s))
                .map(|s| change(*s))
                .collect::<Vec<_>>();
            Ok(PullPage {
                next_cursor: if scanned.is_empty() { since } else { end },
                has_more: end < self.total,
                latest_seq: self.total,
                count: changes.len() as i64,
                changes,
            })
        }
        async fn schema_version(&self) -> AppResult<i32> {
            Ok(25)
        }
    }

    /// Answers with a fixed list of pages, whatever is asked (to feed the checks bad data).
    struct Scripted(Mutex<Vec<PullPage>>);
    impl SyncTransport for Scripted {
        async fn push(&self, _b: &PushBatch) -> AppResult<PushResponse> {
            unreachable!()
        }
        async fn pull(&self, _s: i64, _l: u32, _o: bool) -> AppResult<PullPage> {
            Ok(self.0.lock().unwrap().remove(0))
        }
        async fn schema_version(&self) -> AppResult<i32> {
            Ok(25)
        }
    }
    fn page(next: i64, more: bool, seqs: &[i64]) -> PullPage {
        PullPage {
            next_cursor: next,
            has_more: more,
            latest_seq: 99,
            count: seqs.len() as i64,
            changes: seqs.iter().map(|s| change(*s)).collect(),
        }
    }

    #[tokio::test]
    async fn reads_all_pages_in_order_and_follows_the_cursor() {
        let server = FakeServer::new(25);
        let got = fetch_since(&server, 0, 10, false).await.unwrap();
        assert_eq!(got.changes.len(), 25);
        assert_eq!(got.changes.iter().map(|c| c.seq).collect::<Vec<_>>(), (1..=25).collect::<Vec<_>>());
        assert_eq!((got.next_cursor, got.latest_seq, got.pages), (25, 25, 3));
        let calls = server.calls.lock().unwrap().clone();
        assert_eq!(calls, vec![(0, 10, false), (10, 10, false), (20, 10, false)]);
    }

    #[tokio::test]
    async fn starts_after_the_given_cursor() {
        let server = FakeServer::new(25);
        let got = fetch_since(&server, 20, 10, false).await.unwrap();
        assert_eq!(got.changes.iter().map(|c| c.seq).collect::<Vec<_>>(), vec![21, 22, 23, 24, 25]);
        assert_eq!((got.next_cursor, got.pages), (25, 1));
    }

    #[tokio::test]
    async fn nothing_new_keeps_the_cursor() {
        let server = FakeServer::new(25);
        let got = fetch_since(&server, 25, 10, false).await.unwrap();
        assert!(got.changes.is_empty());
        assert_eq!((got.next_cursor, got.pages), (25, 1));
    }

    #[tokio::test]
    async fn an_exact_multiple_of_the_page_size_ends_cleanly() {
        let got = fetch_since(&FakeServer::new(20), 0, 10, false).await.unwrap();
        assert_eq!((got.changes.len(), got.next_cursor, got.pages), (20, 20, 2));
    }

    #[tokio::test]
    async fn a_page_of_only_own_changes_is_followed_not_treated_as_the_end() {
        let mut server = FakeServer::new(20);
        server.own = (1..=10).collect(); // the whole first page is this device's own
        let got = fetch_since(&server, 0, 10, false).await.unwrap();
        assert_eq!(got.changes.iter().map(|c| c.seq).collect::<Vec<_>>(), (11..=20).collect::<Vec<_>>());
        assert_eq!((got.next_cursor, got.pages), (20, 2), "the cursor passes the skipped own changes");
    }

    #[tokio::test]
    async fn include_own_is_passed_through_and_returns_own_changes() {
        let mut server = FakeServer::new(5);
        server.own = vec![2, 3];
        let got = fetch_since(&server, 0, 10, true).await.unwrap();
        assert_eq!(got.changes.len(), 5);
        assert_eq!(server.calls.lock().unwrap()[0], (0, 10, true));
    }

    #[tokio::test]
    async fn the_page_size_is_clamped_to_the_server_limit() {
        let server = FakeServer::new(3);
        fetch_since(&server, 0, 50_000, false).await.unwrap();
        assert_eq!(server.calls.lock().unwrap()[0].1, MAX_PULL_LIMIT);
        let server = FakeServer::new(3);
        fetch_since(&server, 0, 0, false).await.unwrap();
        assert_eq!(server.calls.lock().unwrap()[0].1, 1);
    }

    #[tokio::test]
    async fn a_negative_cursor_is_refused_before_any_call() {
        let server = FakeServer::new(3);
        assert!(fetch_since(&server, -1, 10, false).await.is_err());
        assert!(server.calls.lock().unwrap().is_empty());
        assert!(check_page_request(0, 0).is_err());
        assert!(check_page_request(0, MAX_PULL_LIMIT + 1).is_err());
        assert!(check_page_request(0, MAX_PULL_LIMIT).is_ok());
    }

    #[tokio::test]
    async fn has_more_without_progress_is_an_error_not_an_endless_loop() {
        let t = Scripted(Mutex::new(vec![page(5, true, &[]), page(5, true, &[])]));
        let err = fetch_since(&t, 5, 10, false).await.unwrap_err().to_string();
        assert!(err.contains("did not move the cursor"), "{err}");
    }

    #[tokio::test]
    async fn a_backwards_cursor_is_an_error() {
        let t = Scripted(Mutex::new(vec![page(3, false, &[])]));
        assert!(fetch_since(&t, 5, 10, false).await.unwrap_err().to_string().contains("backwards"));
    }

    #[tokio::test]
    async fn out_of_order_or_repeated_changes_are_an_error() {
        let t = Scripted(Mutex::new(vec![page(9, false, &[7, 6])]));
        assert!(fetch_since(&t, 5, 10, false).await.unwrap_err().to_string().contains("out of order"));
        // a change at or below the starting cursor
        let t = Scripted(Mutex::new(vec![page(9, false, &[5])]));
        assert!(fetch_since(&t, 5, 10, false).await.is_err());
        // a repeat across two pages
        let t = Scripted(Mutex::new(vec![page(7, true, &[6, 7]), page(9, false, &[7, 8, 9])]));
        assert!(fetch_since(&t, 5, 10, false).await.is_err());
    }

    #[tokio::test]
    async fn a_change_beyond_the_page_cursor_is_an_error() {
        let t = Scripted(Mutex::new(vec![page(6, false, &[6, 7])]));
        assert!(fetch_since(&t, 5, 10, false).await.unwrap_err().to_string().contains("beyond"));
    }

    #[tokio::test]
    async fn a_failing_page_returns_the_error_and_no_partial_result() {
        struct FailsOnSecond(Mutex<u32>);
        impl SyncTransport for FailsOnSecond {
            async fn push(&self, _b: &PushBatch) -> AppResult<PushResponse> {
                unreachable!()
            }
            async fn pull(&self, since: i64, _l: u32, _o: bool) -> AppResult<PullPage> {
                let mut n = self.0.lock().unwrap();
                *n += 1;
                if *n == 2 {
                    return Err(AppError::Sync("connection reset".into()));
                }
                Ok(page(since + 2, true, &[since + 1, since + 2]))
            }
            async fn schema_version(&self) -> AppResult<i32> {
                Ok(25)
            }
        }
        let err = fetch_since(&FailsOnSecond(Mutex::new(0)), 0, 2, false).await.unwrap_err();
        assert!(err.to_string().contains("connection reset"));
    }

    #[tokio::test]
    async fn it_stops_after_the_page_cap() {
        struct Endless;
        impl SyncTransport for Endless {
            async fn push(&self, _b: &PushBatch) -> AppResult<PushResponse> {
                unreachable!()
            }
            async fn pull(&self, since: i64, _l: u32, _o: bool) -> AppResult<PullPage> {
                Ok(page(since + 1, true, &[]))
            }
            async fn schema_version(&self) -> AppResult<i32> {
                Ok(25)
            }
        }
        let err = fetch_since(&Endless, 0, 1, false).await.unwrap_err().to_string();
        assert!(err.contains("pull stopped after"), "{err}");
    }

    /// REAL round trip on a scratch database (same setup as `push::tests::manual_push_round_trip_on_a_scratch_database`;
    /// `postgres/` files 001-025 applied, TLS server, restricted `natra_app` account):
    ///
    /// ```text
    /// cargo test --lib sync::pull -- --ignored --nocapture
    /// ```
    /// Device A pushes 5 waiters; device B (new) reads them in pages of 2 (3 calls), then reads
    /// again from its cursor and gets nothing; device A does not get its own changes back unless
    /// it asks for them, but its cursor still passes them.
    #[tokio::test]
    #[ignore = "needs a scratch PostgreSQL with TLS, see the doc comment"]
    async fn manual_paged_pull_on_a_scratch_database() {
        use crate::sync::postgres::{ConnectParams, PostgresTransport};
        use crate::sync::transport::PushEntry;

        struct Bound<'a> {
            t: &'a PostgresTransport,
            restaurant: String,
            device: String,
        }
        impl SyncTransport for Bound<'_> {
            async fn push(&self, b: &PushBatch) -> AppResult<PushResponse> {
                self.t.push(b).await
            }
            async fn pull(&self, since: i64, limit: u32, include_own: bool) -> AppResult<PullPage> {
                self.t.pull(&self.restaurant, &self.device, since, limit, include_own).await
            }
            async fn schema_version(&self) -> AppResult<i32> {
                self.t.fetch_schema_version().await
            }
        }

        let var = |k: &str| std::env::var(k).unwrap_or_else(|_| panic!("set {k}"));
        let params = ConnectParams {
            host: var("NATRA_TEST_PG_HOST"),
            port: var("NATRA_TEST_PG_PORT").parse().expect("port"),
            dbname: var("NATRA_TEST_PG_DB"),
            user: var("NATRA_TEST_PG_USER"),
            password: var("NATRA_TEST_PG_PASSWORD"),
        };
        let ca = std::fs::read(var("NATRA_TEST_PG_CA")).expect("read the CA file");
        let t = PostgresTransport::connect(&params, &ca).await.expect("connect");

        let restaurant = crate::ids::new_id();
        let a = Bound { t: &t, restaurant: restaurant.clone(), device: crate::ids::new_id() };
        let b = Bound { t: &t, restaurant: restaurant.clone(), device: crate::ids::new_id() };

        let entries: Vec<PushEntry> = (1..=5)
            .map(|n| {
                let id = crate::ids::new_id();
                PushEntry {
                    queue_id: Some(n),
                    table_name: "waiters".into(),
                    operation: "insert".into(),
                    record_id: id.clone(),
                    payload: json!({
                        "id": id, "full_name": format!("Pull Waiter {n}"), "phone": null, "profile_photo": null,
                        "is_active": 1, "created_at": "2026-12-09 08:00:00", "updated_at": "2026-12-09 08:00:00",
                        "restaurant_id": restaurant, "device_id": a.device, "deleted_at": null
                    }),
                }
            })
            .collect();
        let batch = PushBatch { restaurant_id: restaurant.clone(), device_id: a.device.clone(), entries };
        let pushed = a.push(&batch).await.expect("push");
        assert_eq!(pushed.errors, 0, "{pushed:?}");

        let got = fetch_since(&b, 0, 2, false).await.expect("B pulls");
        assert_eq!(got.changes.len(), 5);
        assert_eq!(got.pages, 3, "5 changes in pages of 2");
        assert!(got.changes.windows(2).all(|w| w[0].seq < w[1].seq));
        assert_eq!(got.next_cursor, got.latest_seq);

        let again = fetch_since(&b, got.next_cursor, 2, false).await.expect("B pulls again");
        assert!(again.changes.is_empty());
        assert_eq!(again.next_cursor, got.next_cursor);

        let own_skipped = fetch_since(&a, 0, 2, false).await.expect("A pulls");
        assert!(own_skipped.changes.is_empty(), "A's own changes are not sent back");
        assert_eq!(own_skipped.next_cursor, got.next_cursor, "but its cursor passes them");
        let own_included = fetch_since(&a, 0, 2, true).await.expect("A pulls with own");
        assert_eq!(own_included.changes.len(), 5);
    }
}
