//! Tauri commands for application settings and sync configuration.

use tauri::{AppHandle, Manager, State};
use crate::license::gate::require_license;
use crate::license::state::LicenseState;
use crate::session::{require_session, Session};

use crate::database::Db;
use crate::errors::{AppError, AppResult};
use crate::models::Settings;
use crate::services::settings_service;
use crate::sync::config::{SyncConfig, SyncConfigStatus};
use crate::sync::connection_test::ConnectionTestReport;
use crate::sync::postgres::ConnectParams;
use crate::sync::credentials::PasswordStoreState;
use crate::sync::queue::QueueCounts;
use crate::sync::{self, SyncReport};

#[tauri::command]
pub fn get_settings(license: State<LicenseState>, session: State<Session>, db: State<Db>) -> AppResult<Settings> {
    require_license(&license)?;
    require_session(&session)?;
    let conn = db.lock();
    settings_service::get_settings(&conn)
}

#[tauri::command]
pub fn update_general_settings(
    license: State<LicenseState>,
    session: State<Session>,
    db: State<Db>,
    restaurant_name: String,
    currency: String,
) -> AppResult<Settings> {
    require_license(&license)?;
    require_session(&session)?;
    let conn = db.lock();
    settings_service::update_general(&conn, &restaurant_name, &currency)
}

/// Save this device's sync connection (host, port, database, user) and its password.
///
/// `password`: `Some` replaces the stored one, `None` keeps it (so the host can be changed
/// without retyping; refused when none is stored). The password goes to the system credential
/// store only. Returns the non-secret fields, never the password. Does NOT switch sync on:
/// that happens after a successful connection test (P3-07, Sync UI).
#[tauri::command]
pub fn save_sync_config(
    license: State<LicenseState>,
    session: State<Session>,
    db: State<Db>,
    store: State<PasswordStoreState>,
    host: String,
    port: u16,
    dbname: String,
    user: String,
    password: Option<String>,
) -> AppResult<SyncConfig> {
    require_license(&license)?;
    require_session(&session)?;
    let conn = db.lock();
    let config = SyncConfig { host, port, dbname, user };
    sync::config::save(&conn, store.0.as_ref(), &config, password.as_deref())
}

/// "Test connection" for the Sync screen. Tests the values currently typed in the form, so
/// nothing has to be saved first. `password`: `Some` = the typed one, `None` = the stored one.
/// Never writes to the cloud database, and never returns the password. The network call runs
/// without holding the local database lock.
#[tauri::command]
pub async fn test_sync_connection(
    license: State<'_, LicenseState>,
    session: State<'_, Session>,
    store: State<'_, PasswordStoreState>,
    app: AppHandle,
    host: String,
    port: u16,
    dbname: String,
    user: String,
    password: Option<String>,
) -> AppResult<ConnectionTestReport> {
    require_license(&license)?;
    require_session(&session)?;
    let password = match password {
        Some(p) if !p.is_empty() => p,
        Some(_) | None => store.0.get()?.ok_or_else(|| {
            AppError::Validation("Enter the database password (none is saved yet).".into())
        })?,
    };
    let params = ConnectParams { host, port, dbname, user, password };
    let dir = app
        .path()
        .app_data_dir()
        .map_err(|e| AppError::Internal(format!("could not find the app data folder: {e}")))?;
    let ca = sync::config::load_ca(&dir)?;
    sync::connection_test::test_connection(&params, &ca).await
}

/// Everything the Sync screen needs to draw itself: the saved connection (host, port,
/// database, user), whether a password is stored, the state of the CA file and whether sync is
/// on. Never returns the password or the certificate.
#[tauri::command]
pub fn sync_config_status(
    license: State<LicenseState>,
    session: State<Session>,
    db: State<Db>,
    store: State<PasswordStoreState>,
    app: AppHandle,
) -> AppResult<SyncConfigStatus> {
    require_license(&license)?;
    require_session(&session)?;
    let dir = app
        .path()
        .app_data_dir()
        .map_err(|e| AppError::Internal(format!("could not find the app data folder: {e}")))?;
    let conn = db.lock();
    sync::config::status(&conn, store.0.as_ref(), &dir)
}

/// Import the database's CA certificate: the screen lets the person pick a file (HTML file
/// input), reads it in the webview and sends its bytes here. Checked and stored by
/// `sync::config::import_ca` (PEM or DER, no private keys, replaces an earlier import); returns
/// only how many certificates were stored. Does not change anything else (connection, password,
/// `sync_enabled`).
#[tauri::command]
pub fn import_sync_ca(
    license: State<LicenseState>,
    session: State<Session>,
    app: AppHandle,
    file_bytes: Vec<u8>,
) -> AppResult<sync::config::CaImport> {
    require_license(&license)?;
    require_session(&session)?;
    let dir = app
        .path()
        .app_data_dir()
        .map_err(|e| AppError::Internal(format!("could not find the app data folder: {e}")))?;
    sync::config::import_ca(&dir, &file_bytes)
}

/// "Clear" on the Sync screen: removes the saved connection and its password from the system
/// credential store, and switches sync off. The imported CA certificate is kept.
#[tauri::command]
pub fn clear_sync_config(
    license: State<LicenseState>,
    session: State<Session>,
    db: State<Db>,
    store: State<PasswordStoreState>,
) -> AppResult<Settings> {
    require_license(&license)?;
    require_session(&session)?;
    let conn = db.lock();
    sync::config::clear_and_disable(&conn, store.0.as_ref())
}

/// "Turn sync on" (P3-33), after a good connection test on the Sync screen. Refuses unless the
/// saved connection, its password and the CA certificate are all in place, so sync can never be
/// switched on with nothing to connect to. Does not touch the cloud.
#[tauri::command]
pub fn enable_sync(
    license: State<LicenseState>,
    session: State<Session>,
    db: State<Db>,
    store: State<PasswordStoreState>,
    app: AppHandle,
) -> AppResult<Settings> {
    require_license(&license)?;
    require_session(&session)?;
    let dir = app
        .path()
        .app_data_dir()
        .map_err(|e| AppError::Internal(format!("could not find the app data folder: {e}")))?;
    let conn = db.lock();
    let status = sync::config::status(&conn, store.0.as_ref(), &dir)?;
    if !status.ready {
        return Err(AppError::Validation(
            "Save the connection, its password and the database certificate first.".into(),
        ));
    }
    settings_service::enable_sync(&conn)
}

/// Switches sync off but KEEPS the saved connection and password, so it can be turned on again
/// without retyping them. Use `clear_sync_config` to forget them.
#[tauri::command]
pub fn disable_sync(license: State<LicenseState>, session: State<Session>, db: State<Db>) -> AppResult<Settings> {
    require_license(&license)?;
    require_session(&session)?;
    let conn = db.lock();
    settings_service::disable_sync(&conn)
}

/// Trigger a push+pull cycle right now, instead of waiting for the
/// background loop's next tick. Powers a "Sync now" button on the
/// Settings page; returns what the cycle actually did so the UI can
/// show something more useful than "done".
#[tauri::command]
pub async fn sync_now(
    license: State<'_, LicenseState>,
    session: State<'_, Session>,
    db: State<'_, Db>,
    store: State<'_, PasswordStoreState>,
    app: AppHandle,
) -> AppResult<SyncReport> {
    require_license(&license)?;
    require_session(&session)?;
    let dir = app
        .path()
        .app_data_dir()
        .map_err(|e| AppError::Internal(format!("could not find the app data folder: {e}")))?;
    // P4-32: the button is also a chance for the optional online license check; a revocation locks the app.
    let license_id = sync::manager::active_license_id(&license);
    let report = sync::run_once_checking(db.inner(), store.0.as_ref(), &dir, license_id.as_deref()).await?;
    sync::manager::lock_if_revoked(&report, &license, &dir);
    Ok(report)
}

/// Live state for the header indicator (P3-34): is sync on, is a cycle running now, and how the
/// last finished cycle ended (pushed / pulled / rejected counts, error words, `offline`, time).
/// Read-only and cheap; the frontend asks every few seconds while logged in.
#[tauri::command]
pub fn sync_status(license: State<LicenseState>, session: State<Session>, db: State<Db>) -> AppResult<sync::SyncStatus> {
    require_license(&license)?;
    require_session(&session)?;
    sync::manager::status(db.inner())
}

/// Outbox backlog counts (pending / synced / failed), so the Settings
/// page can show whether sync is caught up or something needs
/// attention — without exposing raw queue rows to the frontend.
#[tauri::command]
pub fn sync_queue_status(license: State<LicenseState>, session: State<Session>, db: State<Db>) -> AppResult<QueueCounts> {
    require_license(&license)?;
    require_session(&session)?;
    let conn = db.lock();
    crate::sync::queue::counts(&conn)
}

/// Entries that could not be synced and why, as plain sentences (P3-15): refused by a rule
/// (parked or still being retried), damaged rows, or waiting for the connection. Oldest first,
/// at most 200. Never contains the row data.
#[tauri::command]
pub fn sync_problems(license: State<LicenseState>, session: State<Session>, db: State<Db>) -> AppResult<Vec<crate::sync::problems::Problem>> {
    require_license(&license)?;
    require_session(&session)?;
    let conn = db.lock();
    crate::sync::problems::list(&conn, 200)
}

/// "Try again": gives every parked entry a fresh start (back to pending, attempts 0). Use after
/// the cause was fixed (month reopened, cloud database updated). Returns how many were reset.
#[tauri::command]
pub fn retry_failed_sync(license: State<LicenseState>, session: State<Session>, db: State<Db>) -> AppResult<usize> {
    require_license(&license)?;
    require_session(&session)?;
    let conn = db.lock();
    crate::sync::queue::requeue_failed(&conn)
}

/// Setup code for another computer (P3-30): this device's saved cloud connection (with its
/// password and CA certificate) and the restaurant id as ONE text, encrypted with `passphrase`
/// (at least 8 characters, chosen now, not stored). Administrators only, because the code lets
/// whoever knows the passphrase reach the restaurant's cloud database. The passphrase is checked
/// first; the database lock is held only while reading, not while the key is derived. Never
/// logs, never writes, never queues anything.
#[tauri::command]
pub fn export_setup_code(
    license: State<LicenseState>,
    session: State<Session>,
    db: State<Db>,
    store: State<PasswordStoreState>,
    app: AppHandle,
    passphrase: String,
) -> AppResult<String> {
    require_license(&license)?;
    let user = require_session(&session)?;
    if user.role != crate::models::UserRole::Admin {
        return Err(AppError::Auth("only an administrator can export the setup code".into()));
    }
    sync::setup_code::validate_passphrase(&passphrase)?;
    let dir = app
        .path()
        .app_data_dir()
        .map_err(|e| AppError::Internal(format!("could not find the app data folder: {e}")))?;
    let payload = {
        let conn = db.lock();
        sync::setup_code::build_payload(&conn, store.0.as_ref(), &dir)?
    };
    sync::setup_code::encrypt(&payload, &passphrase)
}
