//! Tauri commands for authentication & first-run setup.
//!
//! Thin wrappers only: acquire the DB lock, delegate to
//! `services::auth_service`, map `AppError` -> `String` at the boundary
//! (handled automatically since `AppError` implements `Serialize`).
//!
//! Since P1-85 these commands also keep the backend `Session` (see
//! `crate::session`) in step with who is logged in. The logic lives in the
//! plain functions below the commands so it can be tested without a running
//! Tauri app.

use rusqlite::Connection;
use tauri::{AppHandle, Manager, State};

use crate::database::Db;
use crate::errors::{AppError, AppResult};
use crate::license::gate::{recheck_at_login, require_license, LicenseDir};
use crate::license::machine::machine_code;
use crate::license::state::LicenseState;
use crate::models::User;
use crate::services::auth_service;
use crate::session::{require_session, Session};

/// Whether first-run setup (creating the admin account) has happened yet.
/// The frontend calls this on launch to decide which screen to show.
#[tauri::command]
pub fn is_initialized(license: State<LicenseState>, db: State<Db>) -> AppResult<bool> {
    require_license(&license)?;
    let conn = db.lock();
    auth_service::is_initialized(&conn)
}

/// First-launch setup: create the sole administrator account. The new admin
/// is logged in right away (the setup screen continues straight into the app).
#[tauri::command]
pub fn initialize_admin(
    license: State<LicenseState>,
    db: State<Db>,
    session: State<Session>,
    username: String,
    password: String,
    full_name: String,
) -> AppResult<User> {
    require_license(&license)?;
    let mut conn = db.lock();
    initialize_and_start_session(&mut conn, &session, &username, &password, &full_name)
}

/// "Join existing restaurant" (P3-28), for a NEW installation: saves the sync connection, takes
/// over the restaurant's id, downloads everything from the cloud (including the shared account)
/// and switches sync on. Works while logged out (there is no account yet) but only on a fresh
/// device; the logic and its refusals are in `sync::join`. `ca_bytes` = the CA certificate file
/// picked on the screen (`None` = the one imported earlier). Returns how many changes arrived.
#[tauri::command]
pub async fn join_restaurant(
    license: State<'_, LicenseState>,
    db: State<'_, Db>,
    store: State<'_, crate::sync::credentials::PasswordStoreState>,
    app: AppHandle,
    host: String,
    port: u16,
    dbname: String,
    user: String,
    password: String,
    restaurant_id: String,
    ca_bytes: Option<Vec<u8>>,
) -> AppResult<crate::sync::join::JoinReport> {
    require_license(&license)?;
    let dir = app
        .path()
        .app_data_dir()
        .map_err(|e| AppError::Internal(format!("could not find the app data folder: {e}")))?;
    let input = crate::sync::join::JoinInput { host, port, dbname, user, password, restaurant_id, ca_bytes };
    crate::sync::join::run(db.inner(), store.0.as_ref(), &dir, &input).await
}

/// "Join existing restaurant" with a SETUP CODE (P3-31) instead of typed fields: the code (made
/// on the first computer by `export_setup_code`) holds the connection, password, CA certificate
/// and restaurant id, encrypted with a passphrase. Same rules as `join_restaurant`: works while
/// logged out, only on a fresh device (checked before the code is opened), a wrong passphrase
/// changes nothing. Returns how many changes arrived.
#[tauri::command]
pub async fn join_with_setup_code(
    license: State<'_, LicenseState>,
    db: State<'_, Db>,
    store: State<'_, crate::sync::credentials::PasswordStoreState>,
    app: AppHandle,
    code: String,
    passphrase: String,
) -> AppResult<crate::sync::join::JoinReport> {
    require_license(&license)?;
    let dir = app
        .path()
        .app_data_dir()
        .map_err(|e| AppError::Internal(format!("could not find the app data folder: {e}")))?;
    crate::sync::join::run_with_setup_code(db.inner(), store.0.as_ref(), &dir, code, passphrase).await
}

/// Credential-based login. On success the backend session is set.
#[tauri::command]
pub fn login(
    license: State<LicenseState>,
    license_dir: State<LicenseDir>,
    db: State<Db>,
    session: State<Session>,
    username: String,
    password: String,
) -> AppResult<User> {
    // Re-verification point 1 (P4-13): the whole license check again, before any password is looked at.
    recheck_at_login(&license, &license_dir.0, machine_code(), chrono::Utc::now())?;
    let conn = db.lock();
    login_and_start_session(&conn, &session, &username, &password)
}

/// End the current session. Harmless when nobody is logged in.
#[tauri::command]
pub fn logout(license: State<LicenseState>, session: State<Session>) -> AppResult<()> {
    require_license(&license)?;
    session.clear();
    Ok(())
}

/// Change the password of the logged-in user (P1-89). Needs a session; the
/// user is the session's user, never an id sent by the frontend. The current
/// password must be right and the new one at least 8 characters (see
/// `auth_service::change_password`). The session stays open afterwards.
#[tauri::command]
pub fn change_password(
    license: State<LicenseState>,
    db: State<Db>,
    session: State<Session>,
    current_password: String,
    new_password: String,
) -> AppResult<()> {
    require_license(&license)?;
    let user = require_session(&session)?;
    let mut conn = db.lock();
    auth_service::change_password(&mut conn, &user.user_id, &current_password, &new_password)
}

/// Re-ask for the logged-in user's password (P3-33: shown before the Sync page opens its
/// controls). The user is the session's user, never an id from the frontend. Changes nothing;
/// a wrong password counts toward the same lockout as `login`.
#[tauri::command]
pub fn confirm_password(license: State<LicenseState>, db: State<Db>, session: State<Session>, password: String) -> AppResult<()> {
    require_license(&license)?;
    let user = require_session(&session)?;
    let conn = db.lock();
    auth_service::confirm_password(&conn, &user.user_id, &password)
}

/// Any login attempt first ends the current session, so a failed attempt can
/// never leave an older login in place: after this call the session is either
/// the newly authenticated user or empty.
pub(crate) fn login_and_start_session(
    conn: &Connection,
    session: &Session,
    username: &str,
    password: &str,
) -> AppResult<User> {
    session.clear();
    let user = auth_service::login(conn, username, password)?;
    session.set(&user);
    Ok(user)
}

/// Creates the first admin and starts their session. A refused setup (already
/// initialized, bad input) leaves the session untouched.
pub(crate) fn initialize_and_start_session(
    conn: &mut Connection,
    session: &Session,
    username: &str,
    password: &str,
    full_name: &str,
) -> AppResult<User> {
    let user = auth_service::initialize_admin(conn, username, password, full_name)?;
    session.set(&user);
    Ok(user)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::migrations;
    use crate::errors::AppError;

    fn db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        migrations::run(&conn).unwrap();
        conn
    }

    #[test]
    fn successful_login_starts_the_session() {
        let mut conn = db();
        let admin = auth_service::initialize_admin(&mut conn, "admin", "supersecret", "Owner").unwrap();
        let session = Session::new();

        let user = login_and_start_session(&conn, &session, "admin", "supersecret").unwrap();
        assert_eq!(user.id, admin.id);
        let current = session.current().expect("session set by login");
        assert_eq!(current.user_id, admin.id);
        assert_eq!(current.username, "admin");
    }

    #[test]
    fn failed_login_leaves_the_session_empty_even_if_one_existed() {
        let mut conn = db();
        let admin = auth_service::initialize_admin(&mut conn, "admin", "supersecret", "Owner").unwrap();
        let session = Session::new();
        session.set(&admin);

        let wrong = login_and_start_session(&conn, &session, "admin", "wrong-password");
        assert!(matches!(wrong, Err(AppError::Auth(_))));
        assert!(session.current().is_none());

        let unknown = login_and_start_session(&conn, &session, "nobody", "whatever");
        assert!(matches!(unknown, Err(AppError::Auth(_))));
        assert!(session.current().is_none());
    }

    #[test]
    fn locked_and_deactivated_accounts_do_not_get_a_session() {
        let mut conn = db();
        auth_service::initialize_admin(&mut conn, "admin", "supersecret", "Owner").unwrap();
        let session = Session::new();
        for _ in 0..5 {
            let _ = login_and_start_session(&conn, &session, "admin", "wrong-password");
        }
        assert!(login_and_start_session(&conn, &session, "admin", "supersecret").is_err(), "locked out");
        assert!(session.current().is_none());

        conn.execute("UPDATE users SET failed_login_attempts = 0, locked_until = NULL, is_active = 0", []).unwrap();
        assert!(login_and_start_session(&conn, &session, "admin", "supersecret").is_err(), "deactivated");
        assert!(session.current().is_none());
    }

    #[test]
    fn first_run_setup_logs_the_new_admin_in() {
        let mut conn = db();
        let session = Session::new();
        let admin = initialize_and_start_session(&mut conn, &session, "admin", "supersecret", "Owner").unwrap();
        assert_eq!(session.current().unwrap().user_id, admin.id);
    }

    #[test]
    fn refused_setup_does_not_start_a_session() {
        let mut conn = db();
        let session = Session::new();
        assert!(initialize_and_start_session(&mut conn, &session, "admin", "abc", "Owner").is_err());
        assert!(session.current().is_none());

        initialize_and_start_session(&mut conn, &session, "admin", "supersecret", "Owner").unwrap();
        session.clear();
        let again = initialize_and_start_session(&mut conn, &session, "admin2", "supersecret", "Other");
        assert!(matches!(again, Err(AppError::AlreadyInitialized)));
        assert!(session.current().is_none());
    }

    #[test]
    fn setup_on_a_joined_device_is_refused_and_starts_no_session() {
        let mut conn = db();
        crate::services::settings_service::enable_sync(&conn).unwrap();
        let session = Session::new();
        let refused = initialize_and_start_session(&mut conn, &session, "admin", "supersecret", "Owner");
        assert!(matches!(refused, Err(AppError::Validation(_))));
        assert!(session.current().is_none());
        let users: i64 = conn.query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0)).unwrap();
        assert_eq!(users, 0);
    }

    #[test]
    fn logout_ends_the_session_and_is_repeatable() {
        let mut conn = db();
        let session = Session::new();
        initialize_and_start_session(&mut conn, &session, "admin", "supersecret", "Owner").unwrap();
        assert!(session.is_logged_in());
        session.clear();
        assert!(!session.is_logged_in());
        session.clear();
        assert!(!session.is_logged_in());
    }

    #[test]
    fn change_password_needs_a_session_and_uses_the_session_user() {
        let mut conn = db();
        let session = Session::new();
        let admin = initialize_and_start_session(&mut conn, &session, "admin", "supersecret", "Owner").unwrap();
        let other_hash = auth_service::hash_password("other-secret").unwrap();
        conn.execute(
            "INSERT INTO users (id, username, password_hash, full_name, role) VALUES ('other-id', 'cashier', ?1, 'Cashier', 'staff')",
            [&other_hash],
        )
        .unwrap();

        // Logged out: the command's first line refuses, so nothing is touched.
        session.clear();
        let refused = require_session(&session);
        assert!(matches!(refused, Err(AppError::Auth(ref m)) if m == crate::session::NOT_LOGGED_IN));

        // Logged in as admin: what the command does, step by step.
        session.set(&admin);
        let user = require_session(&session).unwrap();
        auth_service::change_password(&mut conn, &user.user_id, "supersecret", "brand-new-pass").unwrap();

        assert!(session.is_logged_in(), "the session stays open after a change");
        assert!(auth_service::login(&conn, "admin", "brand-new-pass").is_ok());
        assert!(auth_service::login(&conn, "cashier", "other-secret").is_ok(), "other users are untouched");
    }
}
