//! A PostgreSQL connection bound to this device's restaurant and device ids (P3-22).
//!
//! `SyncTransport` (P3-02) has no restaurant/device arguments on `pull`, because a transport
//! belongs to ONE restaurant and ONE device. `PostgresTransport::pull` needs both, so this thin
//! wrapper keeps them and lets the sync cycle talk to the cloud through the trait only.
//!
//! `push` refuses a batch that names another restaurant or device than the one bound here: such
//! a batch is a local bug, and it is cheaper to catch it before the network than to wait for the
//! server's `device_belongs_to_other_restaurant`.

use std::future::Future;
use std::time::Duration;

use crate::errors::{AppError, AppResult};

use super::postgres::PostgresTransport;
use super::transport::{CompactResult, LicenseStanding, PullPage, PushBatch, PushResponse, StorageUsage, SyncTransport};

/// Longest a single server call (push page, pull page, version check) may take. A connection
/// that went quiet (network dropped, laptop slept) is noticed within this time, instead of
/// holding the cycle open; the connect itself has its own, shorter limit (`postgres.rs`, P3-24).
/// A timed-out push may still have been applied by the server; the entries stay pending and the
/// next cycle resends them, which the server answers with `already_applied` (idempotent).
pub const CALL_TIMEOUT: Duration = Duration::from_secs(60);

/// Run `fut`, but give up after `limit` with a plain message (`what` names the call). The error
/// is an ordinary `AppError::Sync` without a refusal code, so the retry rules treat it as
/// transient: back off and try again, never stop.
pub(crate) async fn with_timeout<T>(
    limit: Duration,
    what: &str,
    fut: impl Future<Output = AppResult<T>>,
) -> AppResult<T> {
    match tokio::time::timeout(limit, fut).await {
        Ok(result) => result,
        Err(_) => Err(AppError::Sync(format!(
            "{what} timed out after {} s; the network may be down or too slow",
            limit.as_secs().max(1)
        ))),
    }
}

pub struct BoundTransport {
    pg: PostgresTransport,
    restaurant_id: String,
    device_id: String,
}

impl BoundTransport {
    pub fn new(pg: PostgresTransport, restaurant_id: String, device_id: String) -> Self {
        BoundTransport { pg, restaurant_id, device_id }
    }
}

impl SyncTransport for BoundTransport {
    async fn push(&self, batch: &PushBatch) -> AppResult<PushResponse> {
        if batch.restaurant_id != self.restaurant_id || batch.device_id != self.device_id {
            return Err(AppError::Internal(
                "the push batch names a different restaurant or device than this connection".into(),
            ));
        }
        with_timeout(CALL_TIMEOUT, "sending changes", self.pg.push(batch)).await
    }

    async fn pull(&self, since: i64, limit: u32, include_own: bool) -> AppResult<PullPage> {
        with_timeout(
            CALL_TIMEOUT,
            "reading changes",
            self.pg.pull(&self.restaurant_id, &self.device_id, since, limit, include_own),
        )
        .await
    }

    async fn schema_version(&self) -> AppResult<i32> {
        with_timeout(CALL_TIMEOUT, "checking the database version", self.pg.fetch_schema_version()).await
    }

    async fn compact_change_log(&self, keep_days: i32, max_rows: i32) -> AppResult<CompactResult> {
        with_timeout(
            CALL_TIMEOUT,
            "tidying the cloud change log",
            self.pg.compact_change_log(&self.restaurant_id, &self.device_id, keep_days, max_rows),
        )
        .await
    }

    async fn storage_usage(&self) -> AppResult<StorageUsage> {
        with_timeout(CALL_TIMEOUT, "checking the cloud storage", self.pg.storage_usage()).await
    }

    async fn license_status(&self, license_id: &str) -> AppResult<LicenseStanding> {
        with_timeout(CALL_TIMEOUT, "checking the license online", self.pg.license_status(license_id)).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::retry::{classify, FailureKind};

    #[tokio::test]
    async fn a_call_that_never_answers_times_out_with_a_transient_error() {
        let err = with_timeout(Duration::from_millis(20), "sending changes", async {
            tokio::time::sleep(Duration::from_secs(30)).await;
            Ok::<(), AppError>(())
        })
        .await
        .unwrap_err();
        assert!(err.to_string().contains("sending changes timed out"), "{err}");
        assert_eq!(classify(&err), FailureKind::Transient, "a timeout backs off, it never stops sync");
    }

    #[tokio::test]
    async fn a_fast_call_passes_its_result_and_its_error_through() {
        let ok = with_timeout(Duration::from_secs(5), "x", async { Ok::<_, AppError>(7) }).await.unwrap();
        assert_eq!(ok, 7);
        let err = with_timeout(Duration::from_secs(5), "x", async { Err::<i32, _>(AppError::Sync("bad_thing: no".into())) })
            .await
            .unwrap_err();
        assert!(err.to_string().contains("bad_thing: no"));
    }
}
