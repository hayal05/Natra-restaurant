//! Authentication & first-run initialization.
//!
//! First launch: `settings.is_initialized = 0` -> the frontend shows an
//! "create administrator" screen -> `initialize_admin` runs once, creates
//! the admin user, and flips `is_initialized` to 1 atomically. Every
//! launch after that goes through `login`.

use bcrypt::{hash, verify, DEFAULT_COST};
use chrono::{NaiveDateTime, Utc};
use rusqlite::Connection;

use crate::database::schema::user_role;
use crate::database::transactions::with_transaction;
use crate::errors::{AppError, AppResult};
use crate::models::User;
use crate::sync::{queue::Operation, record_change};

/// After this many consecutive failed attempts, the account locks.
/// Deliberately per-account, not per-process/IP — this is a local
/// desktop app talking to its own SQLite file, so there's no network
/// layer to rate-limit at. This is the only line of defense against
/// someone (or a script driving the UI) guessing a weak password with
/// an unattended machine.
const MAX_FAILED_ATTEMPTS: i64 = 5;

/// How long an account stays locked once it hits the threshold.
const LOCKOUT_MINUTES: i64 = 15;

const SQLITE_DATETIME_FMT: &str = "%Y-%m-%d %H:%M:%S";

/// Minimum length of a password chosen through `change_password` (P1-89).
/// First-run setup still accepts 6 (`hash_password`); changing it raises the bar.
pub const MIN_NEW_PASSWORD_LEN: usize = 8;

/// bcrypt only uses the first 72 bytes of a password. Longer ones are refused
/// instead of being silently cut, so the person is never told a password is
/// set that is only partly checked.
const MAX_PASSWORD_BYTES: usize = 72;

pub fn hash_password(password: &str) -> AppResult<String> {
    if password.len() < 6 {
        return Err(AppError::Validation(
            "password must be at least 6 characters".into(),
        ));
    }
    hash(password, DEFAULT_COST).map_err(|e| AppError::Internal(e.to_string()))
}

fn verify_password(password: &str, password_hash: &str) -> AppResult<bool> {
    verify(password, password_hash).map_err(|e| AppError::Internal(e.to_string()))
}

/// Whether the system has completed first-run setup yet.
pub fn is_initialized(conn: &Connection) -> AppResult<bool> {
    let initialized: bool = conn.query_row(
        "SELECT is_initialized FROM settings WHERE id = 1",
        [],
        |row| row.get(0),
    )?;
    Ok(initialized)
}

/// Whether this device may still create the restaurant's first administrator (P3-29).
///
/// A restaurant has ONE shared account (see `sync::join`). Creating a second administrator
/// would put two unrelated accounts into the same restaurant once sync runs, so this refuses:
/// - `AlreadyInitialized`: setup already happened, or any user row exists (even a deleted or
///   deactivated one: the restaurant has an account, so an account that arrived by sync or a
///   restore is never "replaced" by a new one);
/// - `Validation` (readable text): this device is joining a restaurant, or has joined one.
///   Signals, all per-device and never synced: sync switched on (`sync_enabled`), data already
///   pulled (`sync_cursor` > 0), or a saved cloud connection (`sync_host`, written by the join
///   before it downloads anything, so a half-finished join is covered too).
///
/// Read-only; a refusal writes nothing and queues nothing.
fn ensure_first_admin_allowed(conn: &Connection) -> AppResult<()> {
    if is_initialized(conn)? {
        return Err(AppError::AlreadyInitialized);
    }
    let users: i64 = conn.query_row("SELECT COUNT(*) FROM users", [], |row| row.get(0))?;
    if users > 0 {
        return Err(AppError::AlreadyInitialized);
    }
    let (sync_enabled, cursor, has_connection): (bool, i64, bool) = conn.query_row(
        "SELECT sync_enabled, sync_cursor, (sync_host IS NOT NULL AND TRIM(sync_host) <> '')
         FROM settings WHERE id = 1",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    if sync_enabled || cursor > 0 || has_connection {
        return Err(AppError::Validation(
            "this computer is joining an existing restaurant, so it cannot create a new administrator. \
             Finish joining with the restaurant's account, or reinstall to start a new restaurant."
                .into(),
        ));
    }
    Ok(())
}

/// First-launch setup: create the sole administrator account and mark
/// the system initialized. Runs in a transaction — either both succeed
/// or neither does, so the app can never end up "initialized" with no
/// admin able to log in.
pub fn initialize_admin(
    conn: &mut Connection,
    username: &str,
    password: &str,
    full_name: &str,
) -> AppResult<User> {
    ensure_first_admin_allowed(conn)?;
    if username.trim().is_empty() || full_name.trim().is_empty() {
        return Err(AppError::Validation("username and full name are required".into()));
    }

    let password_hash = hash_password(password)?;

    with_transaction(conn, |tx| {
        tx.execute(
            "UPDATE settings SET is_initialized = 1, updated_at = datetime('now') WHERE id = 1",
            [],
        )?;
        // Created once, here. Keeps an id that is already present (a device
        // joining an existing restaurant arrives with that restaurant's id).
        crate::services::settings_service::ensure_restaurant_id(tx)?;

        let user_id = crate::ids::new_id();
        tx.execute(
            "INSERT INTO users (id, username, password_hash, full_name, role, restaurant_id, device_id)
             SELECT ?1, ?2, ?3, ?4, ?5, restaurant_id, device_id FROM settings WHERE id = 1",
            rusqlite::params![user_id, username, password_hash, full_name, user_role::ADMIN],
        )?;

        // Outbox (P1-81): the settings change, then the admin that depends on
        // its restaurant_id. Same transaction, so both or neither.
        record_change(tx, "settings", "1", Operation::Update)?;
        record_change(tx, "users", &user_id, Operation::Insert)?;

        let user = tx.query_row(
            "SELECT * FROM users WHERE id = ?1",
            [&user_id],
            User::from_row,
        )?;
        Ok(user)
    })
}

/// Credential-based login. Returns the authenticated user, or a
/// deliberately generic `Auth` error (never reveals whether the
/// username or the password was wrong) — except for the lockout
/// message itself, which is intentionally specific: once someone's
/// past the point of guessing correctly, telling them how long to
/// wait isn't giving anything away, and it's much better UX than a
/// generic "invalid username or password" that leaves a locked-out
/// legitimate user thinking they've forgotten their own password.
pub fn login(conn: &Connection, username: &str, password: &str) -> AppResult<User> {
    let (user, mut failed_attempts, locked_until): (User, i64, Option<String>) = conn
        .query_row("SELECT * FROM users WHERE username = ?1 AND deleted_at IS NULL", [username], |row| {
            Ok((
                User::from_row(row)?,
                row.get("failed_login_attempts")?,
                row.get("locked_until")?,
            ))
        })
        .map_err(|_| AppError::Auth("invalid username or password".into()))?;

    if let Some(locked_until) = locked_until {
        if let Ok(parsed) = NaiveDateTime::parse_from_str(&locked_until, SQLITE_DATETIME_FMT) {
            let remaining = parsed - Utc::now().naive_utc();
            if remaining.num_seconds() > 0 {
                let minutes = ((remaining.num_seconds() as f64) / 60.0).ceil().max(1.0) as i64;
                return Err(AppError::Auth(format!(
                    "too many failed attempts — try again in {minutes} minute{}",
                    if minutes == 1 { "" } else { "s" }
                )));
            }
            // The lockout window has passed — give a clean slate rather
            // than letting one more failure instantly re-lock.
            clear_failed_attempts(conn, &user.id)?;
            failed_attempts = 0;
        }
    }

    if !user.is_active {
        return Err(AppError::Auth("this account has been deactivated".into()));
    }

    if !verify_password(password, &user.password_hash)? {
        record_failed_attempt(conn, &user.id, failed_attempts)?;
        return Err(AppError::Auth("invalid username or password".into()));
    }

    if failed_attempts > 0 {
        clear_failed_attempts(conn, &user.id)?;
    }

    Ok(user)
}

/// Change the password of `user_id` (the logged-in user: the command takes the
/// id from the session, never from the frontend).
///
/// Rules: the CURRENT password must be right; the new one has at least
/// `MIN_NEW_PASSWORD_LEN` characters, at most 72 bytes, and must differ from the
/// current one. A wrong current password counts as a failed attempt and feeds
/// the same lockout as `login`, so a logged-in but unattended screen cannot be
/// used to guess the password. A locked account is refused before anything is
/// checked. The new hash and its outbox entry are written in one transaction;
/// failed checks write nothing to the outbox (the attempt counters are
/// local-only columns).
pub fn change_password(
    conn: &mut Connection,
    user_id: &str,
    current_password: &str,
    new_password: &str,
) -> AppResult<()> {
    // Cheap input checks first: they say nothing about the real password.
    if new_password.chars().count() < MIN_NEW_PASSWORD_LEN {
        return Err(AppError::Validation(format!(
            "new password must be at least {MIN_NEW_PASSWORD_LEN} characters"
        )));
    }
    if new_password.len() > MAX_PASSWORD_BYTES {
        return Err(AppError::Validation(format!(
            "new password must be at most {MAX_PASSWORD_BYTES} bytes"
        )));
    }

    let (password_hash, is_active, failed_attempts, locked_until): (String, bool, i64, Option<String>) = conn
        .query_row(
            "SELECT password_hash, is_active, failed_login_attempts, locked_until
             FROM users WHERE id = ?1 AND deleted_at IS NULL",
            [user_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .map_err(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => AppError::NotFound(format!("user {user_id}")),
            other => AppError::from(other),
        })?;

    if !is_active {
        return Err(AppError::Auth("this account has been deactivated".into()));
    }

    let mut failed_attempts = failed_attempts;
    if let Some(locked_until) = locked_until {
        if let Ok(parsed) = NaiveDateTime::parse_from_str(&locked_until, SQLITE_DATETIME_FMT) {
            let remaining = parsed - Utc::now().naive_utc();
            if remaining.num_seconds() > 0 {
                let minutes = ((remaining.num_seconds() as f64) / 60.0).ceil().max(1.0) as i64;
                return Err(AppError::Auth(format!(
                    "too many failed attempts — try again in {minutes} minute{}",
                    if minutes == 1 { "" } else { "s" }
                )));
            }
            // Window passed: clean slate, same as `login`.
            clear_failed_attempts(conn, user_id)?;
            failed_attempts = 0;
        }
    }

    if !verify_password(current_password, &password_hash)? {
        record_failed_attempt(conn, user_id, failed_attempts)?;
        return Err(AppError::Auth("current password is incorrect".into()));
    }

    if new_password == current_password {
        return Err(AppError::Validation(
            "new password must be different from the current one".into(),
        ));
    }

    let new_hash = hash_password(new_password)?;

    with_transaction(conn, |tx| {
        tx.execute(
            "UPDATE users
             SET password_hash = ?1, failed_login_attempts = 0, locked_until = NULL,
                 updated_at = datetime('now')
             WHERE id = ?2 AND deleted_at IS NULL",
            rusqlite::params![new_hash, user_id],
        )?;
        record_change(tx, "users", user_id, Operation::Update)?;
        Ok(())
    })
}

/// Re-ask for the logged-in user's password before a sensitive screen (P3-33: the Sync page).
/// Checks `password` against `user_id`'s stored hash and changes nothing else. Same lockout rules
/// as `login` / `change_password`: a locked or deactivated account is refused before anything is
/// checked, a wrong password counts as a failed attempt, a right one clears earlier failures.
/// The counters are local-only columns, so nothing reaches the outbox.
pub fn confirm_password(conn: &Connection, user_id: &str, password: &str) -> AppResult<()> {
    let (password_hash, is_active, failed_attempts, locked_until): (String, bool, i64, Option<String>) = conn
        .query_row(
            "SELECT password_hash, is_active, failed_login_attempts, locked_until
             FROM users WHERE id = ?1 AND deleted_at IS NULL",
            [user_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .map_err(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => AppError::NotFound(format!("user {user_id}")),
            other => AppError::from(other),
        })?;

    if !is_active {
        return Err(AppError::Auth("this account has been deactivated".into()));
    }

    let mut failed_attempts = failed_attempts;
    if let Some(locked_until) = locked_until {
        if let Ok(parsed) = NaiveDateTime::parse_from_str(&locked_until, SQLITE_DATETIME_FMT) {
            let remaining = parsed - Utc::now().naive_utc();
            if remaining.num_seconds() > 0 {
                let minutes = ((remaining.num_seconds() as f64) / 60.0).ceil().max(1.0) as i64;
                return Err(AppError::Auth(format!(
                    "too many failed attempts — try again in {minutes} minute{}",
                    if minutes == 1 { "" } else { "s" }
                )));
            }
            clear_failed_attempts(conn, user_id)?;
            failed_attempts = 0;
        }
    }

    if !verify_password(password, &password_hash)? {
        record_failed_attempt(conn, user_id, failed_attempts)?;
        return Err(AppError::Auth("password is incorrect".into()));
    }
    if failed_attempts > 0 {
        clear_failed_attempts(conn, user_id)?;
    }
    Ok(())
}

// The lockout counters below are local-only columns (see `sync::record`), so
// these writes never reach the outbox.
fn record_failed_attempt(conn: &Connection, user_id: &str, previous_attempts: i64) -> AppResult<()> {
    let attempts = previous_attempts + 1;
    if attempts >= MAX_FAILED_ATTEMPTS {
        let locked_until = (Utc::now() + chrono::Duration::minutes(LOCKOUT_MINUTES))
            .format(SQLITE_DATETIME_FMT)
            .to_string();
        conn.execute(
            "UPDATE users SET failed_login_attempts = ?1, locked_until = ?2 WHERE id = ?3",
            rusqlite::params![attempts, locked_until, user_id],
        )?;
    } else {
        conn.execute(
            "UPDATE users SET failed_login_attempts = ?1 WHERE id = ?2",
            rusqlite::params![attempts, user_id],
        )?;
    }
    Ok(())
}

fn clear_failed_attempts(conn: &Connection, user_id: &str) -> AppResult<()> {
    conn.execute(
        "UPDATE users SET failed_login_attempts = 0, locked_until = NULL WHERE id = ?1",
        [user_id],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::migrations;

    fn db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        migrations::run(&conn).unwrap();
        conn
    }

    #[test]
    fn initialize_admin_creates_the_restaurant_id_once() {
        let mut conn = db();
        let before = crate::services::settings_service::get_settings(&conn).unwrap();
        assert!(before.restaurant_id.is_none());

        initialize_admin(&mut conn, "admin", "supersecret", "Owner").unwrap();
        let after = crate::services::settings_service::get_settings(&conn).unwrap();
        let id = after.restaurant_id.expect("restaurant_id set at first-run setup");
        assert_eq!(id.len(), 36);

        // A later startup must not change it.
        crate::services::settings_service::backfill_restaurant_id(&conn).unwrap();
        let again = crate::services::settings_service::get_settings(&conn).unwrap();
        assert_eq!(again.restaurant_id, Some(id));
    }

    #[test]
    fn initialize_admin_keeps_a_restaurant_id_that_was_already_present() {
        let mut conn = db();
        conn.execute("UPDATE settings SET restaurant_id = 'joined-restaurant' WHERE id = 1", []).unwrap();
        initialize_admin(&mut conn, "admin", "supersecret", "Owner").unwrap();
        let s = crate::services::settings_service::get_settings(&conn).unwrap();
        assert_eq!(s.restaurant_id.as_deref(), Some("joined-restaurant"));
    }

    #[test]
    fn first_run_flow_then_login_succeeds() {
        let mut conn = db();
        assert!(!is_initialized(&conn).unwrap());

        let admin = initialize_admin(&mut conn, "admin", "supersecret", "Owner").unwrap();
        assert_eq!(admin.username, "admin");
        assert!(is_initialized(&conn).unwrap());

        let logged_in = login(&conn, "admin", "supersecret").unwrap();
        assert_eq!(logged_in.id, admin.id);
    }

    #[test]
    fn admin_gets_a_uuid_and_a_deleted_user_cannot_log_in() {
        let mut conn = db();
        let admin = initialize_admin(&mut conn, "admin", "supersecret", "Owner").unwrap();
        assert_eq!(admin.id.len(), 36);
        let stamped: bool = conn
            .query_row("SELECT restaurant_id IS NOT NULL FROM users", [], |r| r.get(0))
            .unwrap();
        assert!(stamped);
        conn.execute("UPDATE users SET deleted_at = datetime('now')", []).unwrap();
        assert!(matches!(login(&conn, "admin", "supersecret"), Err(AppError::Auth(_))));
    }

    #[test]
    fn initialize_admin_queues_settings_then_the_admin_in_one_go() {
        let mut conn = db();
        let admin = initialize_admin(&mut conn, "admin", "supersecret", "Owner").unwrap();
        let rows = crate::sync::queue::pending(&conn, 100).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!((rows[0].table_name.as_str(), rows[0].operation), ("settings", Operation::Update));
        assert_eq!((rows[1].table_name.as_str(), rows[1].operation), ("users", Operation::Insert));
        assert_eq!(rows[1].record_id, admin.id);

        let settings: serde_json::Value = serde_json::from_str(rows[0].payload.as_deref().unwrap()).unwrap();
        assert_eq!(settings["is_initialized"], 1);
        assert!(settings["restaurant_id"].is_string(), "the restaurant id is part of the same change");

        let user: serde_json::Value = serde_json::from_str(rows[1].payload.as_deref().unwrap()).unwrap();
        assert_eq!(user["username"], "admin");
        assert!(user["password_hash"].as_str().unwrap().starts_with("$2"), "bcrypt hash travels, never the password");
        assert!(!rows[1].payload.as_deref().unwrap().contains("supersecret"));
        assert!(user.get("failed_login_attempts").is_none() && user.get("locked_until").is_none());
    }

    #[test]
    fn refused_or_repeated_setup_queues_nothing_more() {
        let mut conn = db();
        assert!(initialize_admin(&mut conn, "admin", "abc", "Owner").is_err());
        assert!(initialize_admin(&mut conn, "  ", "supersecret", "Owner").is_err());
        assert!(crate::sync::queue::pending(&conn, 100).unwrap().is_empty());

        initialize_admin(&mut conn, "admin", "supersecret", "Owner").unwrap();
        assert!(initialize_admin(&mut conn, "admin2", "supersecret", "Other").is_err());
        assert_eq!(crate::sync::queue::pending(&conn, 100).unwrap().len(), 2);
    }

    #[test]
    fn failed_logins_lockouts_and_successful_logins_queue_nothing() {
        let mut conn = db();
        initialize_admin(&mut conn, "admin", "supersecret", "Owner").unwrap();
        let before = crate::sync::queue::pending(&conn, 100).unwrap().len();
        for _ in 0..MAX_FAILED_ATTEMPTS {
            let _ = login(&conn, "admin", "wrongpassword");
        }
        conn.execute("UPDATE users SET locked_until = datetime('now', '-1 minute')", []).unwrap();
        login(&conn, "admin", "supersecret").unwrap();
        assert_eq!(crate::sync::queue::pending(&conn, 100).unwrap().len(), before);
    }

    #[test]
    fn cannot_initialize_twice() {
        let mut conn = db();
        initialize_admin(&mut conn, "admin", "supersecret", "Owner").unwrap();
        let second = initialize_admin(&mut conn, "admin2", "supersecret", "Someone Else");
        assert!(matches!(second, Err(AppError::AlreadyInitialized)));
    }

    /// Row counts that must not move when setup is refused.
    fn setup_footprint(conn: &Connection) -> (i64, i64, bool) {
        let users: i64 = conn.query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0)).unwrap();
        let queued = crate::sync::queue::pending(conn, 100).unwrap().len() as i64;
        (users, queued, is_initialized(conn).unwrap())
    }

    #[test]
    fn existing_users_block_setup_even_when_the_initialized_flag_is_off() {
        let mut conn = db();
        initialize_admin(&mut conn, "admin", "supersecret", "Owner").unwrap();
        conn.execute("UPDATE settings SET is_initialized = 0", []).unwrap();
        let before = setup_footprint(&conn);

        let second = initialize_admin(&mut conn, "admin2", "supersecret", "Other");
        assert!(matches!(second, Err(AppError::AlreadyInitialized)));
        assert_eq!(setup_footprint(&conn), before, "nothing created, nothing queued");
    }

    #[test]
    fn a_deleted_or_deactivated_user_still_counts_as_an_account() {
        let mut conn = db();
        initialize_admin(&mut conn, "admin", "supersecret", "Owner").unwrap();
        conn.execute("UPDATE settings SET is_initialized = 0", []).unwrap();
        conn.execute("UPDATE users SET deleted_at = datetime('now'), is_active = 0", []).unwrap();
        let second = initialize_admin(&mut conn, "admin2", "supersecret", "Other");
        assert!(matches!(second, Err(AppError::AlreadyInitialized)));
    }

    #[test]
    fn a_device_that_joined_cannot_create_an_administrator() {
        // Sync switched on = the device belongs to a restaurant.
        let mut conn = db();
        crate::services::settings_service::enable_sync(&conn).unwrap();
        let before = setup_footprint(&conn);
        let err = initialize_admin(&mut conn, "admin", "supersecret", "Owner").unwrap_err();
        assert!(matches!(err, AppError::Validation(_)), "{err}");
        assert!(err.to_string().contains("joining an existing restaurant"), "{err}");
        assert_eq!(setup_footprint(&conn), before);
        assert!(!is_initialized(&conn).unwrap());
    }

    #[test]
    fn data_already_downloaded_blocks_setup() {
        let mut conn = db();
        crate::sync::cursor::advance(&conn, 7).unwrap();
        let before = setup_footprint(&conn);
        let err = initialize_admin(&mut conn, "admin", "supersecret", "Owner").unwrap_err();
        assert!(matches!(err, AppError::Validation(_)), "{err}");
        assert_eq!(setup_footprint(&conn), before);
    }

    #[test]
    fn a_saved_cloud_connection_blocks_setup_a_half_finished_join() {
        let mut conn = db();
        conn.execute("UPDATE settings SET sync_host = 'db.example.com' WHERE id = 1", []).unwrap();
        let before = setup_footprint(&conn);
        let err = initialize_admin(&mut conn, "admin", "supersecret", "Owner").unwrap_err();
        assert!(matches!(err, AppError::Validation(_)), "{err}");
        assert_eq!(setup_footprint(&conn), before);

        // A blank host is "not configured".
        conn.execute("UPDATE settings SET sync_host = '   ' WHERE id = 1", []).unwrap();
        initialize_admin(&mut conn, "admin", "supersecret", "Owner").unwrap();
    }

    #[test]
    fn a_plain_new_device_can_still_create_the_first_administrator() {
        let mut conn = db();
        // A device id and a random restaurant id exist from the first start; they are not "joined".
        crate::services::settings_service::ensure_device_id(&conn).unwrap();
        crate::services::settings_service::ensure_restaurant_id(&conn).unwrap();
        assert!(initialize_admin(&mut conn, "admin", "supersecret", "Owner").is_ok());
    }

    #[test]
    fn wrong_password_is_rejected() {
        let mut conn = db();
        initialize_admin(&mut conn, "admin", "supersecret", "Owner").unwrap();
        let result = login(&conn, "admin", "wrongpassword");
        assert!(matches!(result, Err(AppError::Auth(_))));
    }

    #[test]
    fn account_locks_after_max_failed_attempts() {
        let mut conn = db();
        initialize_admin(&mut conn, "admin", "supersecret", "Owner").unwrap();

        for _ in 0..MAX_FAILED_ATTEMPTS {
            let _ = login(&conn, "admin", "wrongpassword");
        }

        // Even the *correct* password must now be rejected — that's the
        // whole point of a lockout.
        let result = login(&conn, "admin", "supersecret");
        match result {
            Err(AppError::Auth(msg)) => assert!(msg.contains("try again"), "unexpected message: {msg}"),
            other => panic!("expected a lockout error, got {other:?}"),
        }
    }

    #[test]
    fn successful_login_resets_the_failed_attempt_counter() {
        let mut conn = db();
        initialize_admin(&mut conn, "admin", "supersecret", "Owner").unwrap();

        // A few failures, but not enough to lock.
        for _ in 0..(MAX_FAILED_ATTEMPTS - 1) {
            let _ = login(&conn, "admin", "wrongpassword");
        }
        login(&conn, "admin", "supersecret").unwrap();

        let attempts: i64 = conn
            .query_row("SELECT failed_login_attempts FROM users WHERE username = 'admin'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(attempts, 0);
    }

    #[test]
    fn lockout_expiry_gives_a_clean_slate() {
        let mut conn = db();
        initialize_admin(&mut conn, "admin", "supersecret", "Owner").unwrap();

        for _ in 0..MAX_FAILED_ATTEMPTS {
            let _ = login(&conn, "admin", "wrongpassword");
        }
        // Simulate the lockout window having already passed.
        conn.execute(
            "UPDATE users SET locked_until = datetime('now', '-1 minute') WHERE username = 'admin'",
            [],
        )
        .unwrap();

        // The correct password now works again, without needing to wait
        // for another MAX_FAILED_ATTEMPTS worth of tries.
        let user = login(&conn, "admin", "supersecret").unwrap();
        assert_eq!(user.username, "admin");

        let (attempts, locked_until): (i64, Option<String>) = conn
            .query_row(
                "SELECT failed_login_attempts, locked_until FROM users WHERE username = 'admin'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(attempts, 0);
        assert!(locked_until.is_none());
    }

    #[test]
    fn unknown_username_does_not_panic_or_touch_lockout_state() {
        let conn = db();
        let result = login(&conn, "nobody", "whatever");
        assert!(matches!(result, Err(AppError::Auth(_))));
    }

    #[test]
    fn failed_init_does_not_partially_apply() {
        // password too short -> hash_password fails before the transaction
        // even starts, so neither the user nor the settings flip happens.
        let mut conn = db();
        let result = initialize_admin(&mut conn, "admin", "abc", "Owner");
        assert!(result.is_err());
        assert!(!is_initialized(&conn).unwrap());
        let count: i64 = conn.query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0)).unwrap();
        assert_eq!(count, 0);
    }

    // ---- change_password (P1-89) ----

    fn admin_id(conn: &Connection) -> String {
        conn.query_row("SELECT id FROM users WHERE username = 'admin'", [], |r| r.get(0)).unwrap()
    }

    fn stored_hash(conn: &Connection) -> String {
        conn.query_row("SELECT password_hash FROM users WHERE username = 'admin'", [], |r| r.get(0)).unwrap()
    }

    #[test]
    fn change_password_works_and_only_the_new_password_logs_in() {
        let mut conn = db();
        initialize_admin(&mut conn, "admin", "supersecret", "Owner").unwrap();
        let id = admin_id(&conn);

        change_password(&mut conn, &id, "supersecret", "brand-new-pass").unwrap();

        assert!(login(&conn, "admin", "brand-new-pass").is_ok());
        assert!(matches!(login(&conn, "admin", "supersecret"), Err(AppError::Auth(_))));
    }

    #[test]
    fn wrong_current_password_is_refused_and_changes_nothing() {
        let mut conn = db();
        initialize_admin(&mut conn, "admin", "supersecret", "Owner").unwrap();
        let id = admin_id(&conn);
        let before = stored_hash(&conn);
        let queued = crate::sync::queue::pending(&conn, 100).unwrap().len();

        let result = change_password(&mut conn, &id, "not-the-password", "brand-new-pass");
        assert!(matches!(result, Err(AppError::Auth(_))));
        assert_eq!(stored_hash(&conn), before);
        assert_eq!(crate::sync::queue::pending(&conn, 100).unwrap().len(), queued, "nothing queued");
        assert!(login(&conn, "admin", "supersecret").is_ok(), "old password still works");
    }

    #[test]
    fn new_password_needs_at_least_eight_characters() {
        let mut conn = db();
        initialize_admin(&mut conn, "admin", "supersecret", "Owner").unwrap();
        let id = admin_id(&conn);
        let before = stored_hash(&conn);

        // 7 characters: refused, even though setup would have accepted 6.
        let short = change_password(&mut conn, &id, "supersecret", "abcdefg");
        assert!(matches!(short, Err(AppError::Validation(_))));
        assert_eq!(stored_hash(&conn), before);

        // Exactly 8 is fine.
        change_password(&mut conn, &id, "supersecret", "abcdefgh").unwrap();
        assert!(login(&conn, "admin", "abcdefgh").is_ok());
    }

    #[test]
    fn length_is_counted_in_characters_not_bytes() {
        let mut conn = db();
        initialize_admin(&mut conn, "admin", "supersecret", "Owner").unwrap();
        let id = admin_id(&conn);
        // 4 characters, 8 bytes: still too short.
        assert!(matches!(
            change_password(&mut conn, &id, "supersecret", "éééé"),
            Err(AppError::Validation(_))
        ));
        // 8 two-byte characters (16 bytes): accepted.
        change_password(&mut conn, &id, "supersecret", "éééééééé").unwrap();
        assert!(login(&conn, "admin", "éééééééé").is_ok());
    }

    #[test]
    fn too_long_for_bcrypt_is_refused_not_truncated() {
        let mut conn = db();
        initialize_admin(&mut conn, "admin", "supersecret", "Owner").unwrap();
        let id = admin_id(&conn);
        let too_long = "x".repeat(MAX_PASSWORD_BYTES + 1);
        assert!(matches!(
            change_password(&mut conn, &id, "supersecret", &too_long),
            Err(AppError::Validation(_))
        ));
        let longest = "y".repeat(MAX_PASSWORD_BYTES);
        change_password(&mut conn, &id, "supersecret", &longest).unwrap();
        assert!(login(&conn, "admin", &longest).is_ok());
    }

    #[test]
    fn the_new_password_must_differ_from_the_current_one() {
        let mut conn = db();
        initialize_admin(&mut conn, "admin", "supersecret", "Owner").unwrap();
        let id = admin_id(&conn);
        let before = stored_hash(&conn);
        let same = change_password(&mut conn, &id, "supersecret", "supersecret");
        assert!(matches!(same, Err(AppError::Validation(_))));
        assert_eq!(stored_hash(&conn), before);
    }

    #[test]
    fn wrong_current_passwords_lock_the_account_like_login_does() {
        let mut conn = db();
        initialize_admin(&mut conn, "admin", "supersecret", "Owner").unwrap();
        let id = admin_id(&conn);

        for _ in 0..MAX_FAILED_ATTEMPTS {
            let _ = change_password(&mut conn, &id, "guess-guess", "brand-new-pass");
        }
        // Locked: even the correct current password is refused now, for both
        // change_password and login.
        match change_password(&mut conn, &id, "supersecret", "brand-new-pass") {
            Err(AppError::Auth(msg)) => assert!(msg.contains("try again"), "unexpected message: {msg}"),
            other => panic!("expected a lockout error, got {other:?}"),
        }
        assert!(login(&conn, "admin", "supersecret").is_err());
        assert!(login(&conn, "admin", "brand-new-pass").is_err(), "nothing was changed");
    }

    #[test]
    fn an_expired_lockout_gives_a_clean_slate_for_change_password() {
        let mut conn = db();
        initialize_admin(&mut conn, "admin", "supersecret", "Owner").unwrap();
        let id = admin_id(&conn);
        for _ in 0..MAX_FAILED_ATTEMPTS {
            let _ = change_password(&mut conn, &id, "guess-guess", "brand-new-pass");
        }
        conn.execute("UPDATE users SET locked_until = datetime('now', '-1 minute')", []).unwrap();

        change_password(&mut conn, &id, "supersecret", "brand-new-pass").unwrap();
        let (attempts, locked): (i64, Option<String>) = conn
            .query_row("SELECT failed_login_attempts, locked_until FROM users", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        assert_eq!(attempts, 0);
        assert!(locked.is_none());
    }

    #[test]
    fn success_clears_earlier_failed_attempts() {
        let mut conn = db();
        initialize_admin(&mut conn, "admin", "supersecret", "Owner").unwrap();
        let id = admin_id(&conn);
        for _ in 0..(MAX_FAILED_ATTEMPTS - 1) {
            let _ = change_password(&mut conn, &id, "guess-guess", "brand-new-pass");
        }
        change_password(&mut conn, &id, "supersecret", "brand-new-pass").unwrap();
        let attempts: i64 = conn.query_row("SELECT failed_login_attempts FROM users", [], |r| r.get(0)).unwrap();
        assert_eq!(attempts, 0);
    }

    #[test]
    fn unknown_deleted_and_deactivated_users_cannot_change_a_password() {
        let mut conn = db();
        initialize_admin(&mut conn, "admin", "supersecret", "Owner").unwrap();
        let id = admin_id(&conn);

        assert!(matches!(
            change_password(&mut conn, "no-such-user", "supersecret", "brand-new-pass"),
            Err(AppError::NotFound(_))
        ));

        conn.execute("UPDATE users SET is_active = 0", []).unwrap();
        assert!(matches!(
            change_password(&mut conn, &id, "supersecret", "brand-new-pass"),
            Err(AppError::Auth(_))
        ));

        conn.execute("UPDATE users SET is_active = 1, deleted_at = datetime('now')", []).unwrap();
        assert!(matches!(
            change_password(&mut conn, &id, "supersecret", "brand-new-pass"),
            Err(AppError::NotFound(_))
        ));
    }

    #[test]
    fn a_change_queues_one_users_update_with_the_new_hash_and_no_password() {
        let mut conn = db();
        initialize_admin(&mut conn, "admin", "supersecret", "Owner").unwrap();
        let id = admin_id(&conn);
        let before = crate::sync::queue::pending(&conn, 100).unwrap().len();

        change_password(&mut conn, &id, "supersecret", "brand-new-pass").unwrap();

        let rows = crate::sync::queue::pending(&conn, 100).unwrap();
        assert_eq!(rows.len(), before + 1);
        let last = rows.last().unwrap();
        assert_eq!((last.table_name.as_str(), last.operation), ("users", Operation::Update));
        assert_eq!(last.record_id, id);

        let payload = last.payload.as_deref().unwrap();
        assert!(!payload.contains("supersecret") && !payload.contains("brand-new-pass"), "no plain password in the outbox");
        let json: serde_json::Value = serde_json::from_str(payload).unwrap();
        assert_eq!(json["password_hash"].as_str().unwrap(), stored_hash(&conn), "the new hash travels");
        assert!(verify_password("brand-new-pass", json["password_hash"].as_str().unwrap()).unwrap());
        assert!(json.get("failed_login_attempts").is_none() && json.get("locked_until").is_none());
    }

    #[test]
    fn only_the_given_user_is_changed() {
        let mut conn = db();
        initialize_admin(&mut conn, "admin", "supersecret", "Owner").unwrap();
        let admin = admin_id(&conn);
        let other_hash = hash_password("other-secret").unwrap();
        conn.execute(
            "INSERT INTO users (id, username, password_hash, full_name, role) VALUES ('other-id', 'cashier', ?1, 'Cashier', 'staff')",
            [&other_hash],
        )
        .unwrap();

        change_password(&mut conn, &admin, "supersecret", "brand-new-pass").unwrap();

        let still: String = conn.query_row("SELECT password_hash FROM users WHERE id = 'other-id'", [], |r| r.get(0)).unwrap();
        assert_eq!(still, other_hash);
        assert!(login(&conn, "cashier", "other-secret").is_ok());
    }

    #[test]
    fn confirm_password_accepts_only_the_right_password_and_changes_nothing() {
        let mut conn = db();
        initialize_admin(&mut conn, "admin", "supersecret", "Owner").unwrap();
        let id = admin_id(&conn);
        let before = stored_hash(&conn);
        let queued = crate::sync::queue::pending(&conn, 100).unwrap().len();

        confirm_password(&conn, &id, "supersecret").unwrap();
        assert!(matches!(confirm_password(&conn, &id, "not-it"), Err(AppError::Auth(_))));
        assert_eq!(stored_hash(&conn), before);
        assert_eq!(crate::sync::queue::pending(&conn, 100).unwrap().len(), queued, "nothing queued");
    }

    #[test]
    fn confirm_password_feeds_the_same_lockout_and_success_clears_it() {
        let mut conn = db();
        initialize_admin(&mut conn, "admin", "supersecret", "Owner").unwrap();
        let id = admin_id(&conn);
        for _ in 0..(MAX_FAILED_ATTEMPTS - 1) {
            let _ = confirm_password(&conn, &id, "guess-guess");
        }
        confirm_password(&conn, &id, "supersecret").unwrap();
        let attempts: i64 = conn.query_row("SELECT failed_login_attempts FROM users", [], |r| r.get(0)).unwrap();
        assert_eq!(attempts, 0);

        for _ in 0..MAX_FAILED_ATTEMPTS {
            let _ = confirm_password(&conn, &id, "guess-guess");
        }
        // Locked: even the right password is refused, here and at the login screen.
        let err = confirm_password(&conn, &id, "supersecret").unwrap_err().to_string();
        assert!(err.contains("too many failed attempts"), "{err}");
        assert!(login(&conn, "admin", "supersecret").is_err());
    }

    #[test]
    fn confirm_password_refuses_unknown_and_deactivated_users() {
        let mut conn = db();
        initialize_admin(&mut conn, "admin", "supersecret", "Owner").unwrap();
        let id = admin_id(&conn);
        assert!(matches!(confirm_password(&conn, "no-such-user", "supersecret"), Err(AppError::NotFound(_))));
        conn.execute("UPDATE users SET is_active = 0", []).unwrap();
        assert!(matches!(confirm_password(&conn, &id, "supersecret"), Err(AppError::Auth(_))));
    }
}
