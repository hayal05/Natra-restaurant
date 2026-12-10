//! Optional cloud sync (Raff PostgreSQL, see docs/OFFLINE_SYNC_PLAN.md).
//!
//! The app is fully functional offline with this module doing nothing
//! at all — `settings.sync_enabled` (see `services::settings_service`)
//! gates every bit of it. When it's on:
//!
//! - `queue` is the local outbox (`sync_queue` table): every synced
//!   mutation lands here first, durably, before it ever touches the
//!   network.
//! - `transport` is the remote side's interface (`SyncTransport`); the
//!   PostgreSQL implementation arrives in P3-04 and later.
//! - `postgres` opens the verified TLS connection to the Raff database
//!   (`PostgresTransport::connect`, P3-04).
//! - `credentials` + `config` hold this device's sync connection: the
//!   non-secret fields in `settings.sync_*`, the password in the OS
//!   credential store (P3-05).
//! - `connection_test` is the "Test connection" report: login, schema
//!   version, what the account may do (P3-07).
//! - `outbox` reads the next batch to push from the queue, oldest first,
//!   within the entry/size limits (P3-11).
//! - `push` maps the server's answer for one pushed batch back to outbox
//!   entries: synced, rejected by a rule, or unanswered (P3-12).
//! - `mark` writes a push result back into the outbox: synced, or
//!   attempts + 1 with the server's reason (P3-13).
//! - `retry` is the push loop's backoff and its sorting of whole-call
//!   failures into "try later" and "stop" (P3-14).
//! - `problems` turns refusals into plain sentences, decides which are
//!   permanent (parked at once) and lists what needs attention (P3-15).
//! - `apply` writes pulled changes into the local tables in the caller's
//!   transaction, without queueing them (P3-18).
//! - `commit` applies a fetched set AND moves the cursor in one local
//!   transaction: all or nothing (P3-21).
//! - `pull` reads every page after a cursor (`fetch_since`) and checks the
//!   pages make sense (P3-17).
//! - `cursor` is this device's pull cursor (server `seq` of the last change
//!   applied), kept in `settings.sync_cursor` and only ever moved forward (P3-16).
//! - `conflict` is the last-write-wins comparison on `updated_at`;
//!   `policy` is the per-table rule built on it (append-only, sticky
//!   settlement/reversal, closed month beats open; P3-20).
//! - `bound` is the Postgres connection tied to this restaurant and device, so it
//!   fits the `SyncTransport` trait (P3-22) and puts a time limit on every call (P3-24).
//! - `cycle` is one push-then-pull cycle over any `SyncTransport`; tested with a
//!   fake server (P3-22).
//! - `join` is the "Join existing restaurant" flow of a new device: adopt the shared
//!   restaurant id, download everything, check the account arrived (P3-28).
//! - `setup_code` is this device's connection as one passphrase-encrypted text for another
//!   computer to import (P3-30).
//! - `two_device_tests` is the end-to-end check: two local databases and a scratch PostgreSQL,
//!   sales on both, identical after syncing (P3-38; the live test is `#[ignore]`d).
//! - `offline_backlog_tests` checks a long offline stretch (1,000+ entries) is sent in order and
//!   exactly once when the connection returns, with a fake cloud (P3-39).
//! - `kill_mid_push_tests` cancels a cycle in the middle of a push and checks the restart
//!   sends no duplicates and loses nothing (P3-40).
//! - `price_conflict_tests` edits one item's price on both devices and checks the later edit wins
//!   on both, in either sync order (P3-41; the live test is `#[ignore]`d).
//! - `clock_skew_tests` checks a device whose clock is 2 hours ahead changes neither the data nor
//!   the order sync delivers (P3-42; the live test is `#[ignore]`d).
//! - `pull_kill_tests` kills the app while a pull is reading pages and while it is applying them, and
//!   checks the database keeps no partial state (rows, cursor and triggers all as before) and the
//!   restart resumes from the saved cursor (P5-07).
//! - `retention` asks the cloud database once a day to drop old, superseded change-log rows
//!   (`compact_change_log`, P5-10c); housekeeping that can never fail a sync cycle.
//! - `storage_monitor` asks the cloud database how big it is (`storage_usage`, P5-11), once an
//!   hour after a clean cycle, and turns it into Ok / Warning (70 %) / Critical (90 %) of the 2 GB
//!   limit for the screens; it can never fail a sync cycle.
//! - `manager` opens the real connection, runs `cycle`, and drives the
//!   periodic background loop that runs it automatically.

pub mod apply;
pub mod bound;
pub mod commit;
pub mod config;
pub mod conflict;
pub mod connection_test;
pub mod credentials;
pub mod cycle;
pub mod cursor;
pub mod join;
pub mod license_check;
pub mod manager;
pub mod mark;
pub mod outbox;
pub mod policy;
pub mod postgres;
pub mod problems;
pub mod pull;
pub mod push;
pub mod queue;
pub mod record;
pub mod retention;
pub mod retry;
pub mod setup_code;
pub mod storage_monitor;
pub mod transport;

#[cfg(test)]
mod outbox_day_tests;
#[cfg(test)]
mod clock_skew_tests;
#[cfg(test)]
mod kill_mid_push_tests;
#[cfg(test)]
mod offline_backlog_tests;
#[cfg(test)]
mod password_sync_tests;
#[cfg(test)]
mod price_conflict_tests;
#[cfg(test)]
mod pull_kill_tests;
#[cfg(test)]
mod two_device_tests;
#[cfg(test)]
mod weeks_offline_tests;

pub use record::{record_change, SYNCABLE_TABLES};
pub use manager::{run_once, run_once_checking, start_background, SyncReport, SyncStatus};
