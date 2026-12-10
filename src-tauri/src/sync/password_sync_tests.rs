//! Two-device test of the shared account's password (P3-32).
//!
//! Device A changes the password; what A would push is turned into pulled changes and applied on
//! device B exactly as a real pull does (`commit::apply_and_advance`). No network and no server:
//! the cloud's own rule for password changes is tested in `postgres/tests/023_*`.

use rusqlite::Connection;
use serde_json::Value;

use crate::database::migrations;
use crate::services::auth_service;
use crate::sync::commit;
use crate::sync::pull::Fetched;
use crate::sync::queue;
use crate::sync::transport::PullChange;

const OLD: &str = "first-password";
const NEW: &str = "second-password";

fn new_device() -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
    migrations::run(&conn).unwrap();
    conn
}

/// What device `conn` has queued so far, as the server would hand it to another device.
fn as_pulled(conn: &Connection, from_seq: i64) -> Vec<PullChange> {
    queue::pending(conn, 1000)
        .unwrap()
        .into_iter()
        .enumerate()
        .map(|(i, e)| PullChange {
            seq: i as i64 + 1,
            table_name: e.table_name,
            record_id: e.record_id,
            op: e.operation.as_str().to_string(),
            payload: serde_json::from_str::<Value>(e.payload.as_deref().unwrap()).unwrap(),
            device_id: Some("device-a".into()),
            created_at: None,
        })
        .filter(|c| c.seq > from_seq)
        .collect()
}

fn apply(conn: &mut Connection, changes: Vec<PullChange>) {
    let next_cursor = changes.last().map_or(0, |c| c.seq);
    let fetched = Fetched { changes, next_cursor, latest_seq: next_cursor, pages: 1 };
    commit::apply_and_advance(conn, &fetched).unwrap();
}

/// Device A with the account, and device B that already pulled it (the join).
fn two_devices() -> (Connection, Connection, i64) {
    let mut a = new_device();
    auth_service::initialize_admin(&mut a, "owner", OLD, "The Owner").unwrap();
    let mut b = new_device();
    let first = as_pulled(&a, 0);
    let seen = first.len() as i64;
    apply(&mut b, first);
    (a, b, seen)
}

fn failed_attempts(conn: &Connection) -> (i64, Option<String>) {
    conn.query_row("SELECT failed_login_attempts, locked_until FROM users", [], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
}

#[test]
fn a_password_changed_on_one_device_works_on_the_other_after_sync() {
    let (mut a, mut b, seen) = two_devices();
    assert!(auth_service::login(&b, "owner", OLD).is_ok(), "the joined device logs in with the shared account");

    let user_id: String = a.query_row("SELECT id FROM users", [], |r| r.get(0)).unwrap();
    auth_service::change_password(&mut a, &user_id, OLD, NEW).unwrap();
    assert!(auth_service::login(&a, "owner", NEW).is_ok());

    // Before the sync B still has the old password.
    assert!(auth_service::login(&b, "owner", OLD).is_ok());

    let news = as_pulled(&a, seen);
    assert_eq!(news.len(), 1, "exactly one new change: the user row");
    assert_eq!((news[0].table_name.as_str(), news[0].op.as_str()), ("users", "update"));
    apply(&mut b, news);

    assert!(auth_service::login(&b, "owner", NEW).is_ok(), "the new password is accepted on B");
    assert!(auth_service::login(&b, "owner", OLD).is_err(), "the old one no longer is");
    assert!(queue::pending(&b, 100).unwrap().is_empty(), "applying a pulled change queues nothing on B");
}

#[test]
fn the_plain_password_never_travels_only_the_hash() {
    let (mut a, _b, seen) = two_devices();
    let user_id: String = a.query_row("SELECT id FROM users", [], |r| r.get(0)).unwrap();
    auth_service::change_password(&mut a, &user_id, OLD, NEW).unwrap();
    let news = as_pulled(&a, seen);
    let text = news[0].payload.to_string();
    assert!(!text.contains(NEW) && !text.contains(OLD));
    assert!(news[0].payload["password_hash"].as_str().unwrap().starts_with("$2"));
}

#[test]
fn a_device_locked_out_by_the_old_hash_is_freed_when_the_new_one_arrives() {
    let (mut a, mut b, seen) = two_devices();
    let user_id: String = a.query_row("SELECT id FROM users", [], |r| r.get(0)).unwrap();
    auth_service::change_password(&mut a, &user_id, OLD, NEW).unwrap();

    // Someone types the NEW password on B before B has synced: refused, and after 5 tries locked.
    for _ in 0..5 {
        assert!(auth_service::login(&b, "owner", NEW).is_err());
    }
    let (attempts, locked) = failed_attempts(&b);
    assert!(attempts >= 5 && locked.is_some(), "B is locked out");

    apply(&mut b, as_pulled(&a, seen));
    assert_eq!(failed_attempts(&b), (0, None), "the counters were cleared by the new hash");
    assert!(auth_service::login(&b, "owner", NEW).is_ok());
}

#[test]
fn replaying_the_same_change_does_not_erase_real_failed_attempts() {
    let (mut a, mut b, seen) = two_devices();
    let user_id: String = a.query_row("SELECT id FROM users", [], |r| r.get(0)).unwrap();
    auth_service::change_password(&mut a, &user_id, OLD, NEW).unwrap();
    let news = as_pulled(&a, seen);
    apply(&mut b, news.clone());

    assert!(auth_service::login(&b, "owner", "wrong-password").is_err());
    assert_eq!(failed_attempts(&b).0, 1);

    // The same page again (a retried pull): same hash, so nothing is reset.
    apply(&mut b, news);
    assert_eq!(failed_attempts(&b).0, 1);
    assert!(auth_service::login(&b, "owner", NEW).is_ok());
}

#[test]
fn a_newer_change_made_on_the_other_device_is_not_overwritten_by_an_older_one() {
    let (mut a, mut b, seen) = two_devices();
    let user_id: String = a.query_row("SELECT id FROM users", [], |r| r.get(0)).unwrap();
    auth_service::change_password(&mut a, &user_id, OLD, NEW).unwrap();
    let from_a = as_pulled(&a, seen);

    // B changed it too, later (its updated_at is further in the future than A's change).
    auth_service::change_password(&mut b, &user_id, OLD, "third-password").unwrap();
    b.execute("UPDATE users SET updated_at = '2099-01-01 00:00:00'", []).unwrap();

    apply(&mut b, from_a);
    assert!(auth_service::login(&b, "owner", "third-password").is_ok(), "the later change wins on B");
    assert!(auth_service::login(&b, "owner", NEW).is_err());
}

#[test]
fn lockout_state_never_travels_to_the_other_device() {
    let (a, b, seen) = two_devices();
    for _ in 0..5 {
        let _ = auth_service::login(&a, "owner", "wrong-password");
    }
    assert!(failed_attempts(&a).1.is_some(), "A is locked");
    assert!(as_pulled(&a, seen).is_empty(), "failed logins and lockouts queue nothing");
    assert_eq!(failed_attempts(&b), (0, None));
}
