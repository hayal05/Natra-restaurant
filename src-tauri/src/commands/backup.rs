//! Tauri commands for the daily Excel backup.
//!
//! Thin wrappers only, same convention as every other commands module:
//! acquire what's needed, delegate to `backup`/`services::settings_service`,
//! map `AppError` -> `String` at the boundary (handled automatically
//! since `AppError` implements `Serialize`).

use tauri::{AppHandle, State};
use crate::license::gate::require_license;
use crate::license::state::LicenseState;
use crate::session::{require_session, Session};

use crate::backup;
use crate::database::Db;
use crate::errors::AppResult;
use crate::models::Settings;
use crate::services::settings_service;

/// Current backup configuration and last-run state, for the Settings
/// page (enabled?, where do files go, when did it last run/fail).
#[tauri::command]
pub fn backup_status(license: State<LicenseState>, session: State<Session>, app: AppHandle, db: State<Db>) -> AppResult<backup::BackupStatus> {
    require_license(&license)?;
    require_session(&session)?;
    backup::manager::status(&app, db.inner())
}

/// Powers a "Backup now" button. Ignores the daily cadence — pressing
/// the button always writes a fresh file (if backups are enabled),
/// same way a manual "Sync now" always runs regardless of the
/// background loop's timer.
#[tauri::command]
pub fn backup_now(license: State<LicenseState>, session: State<Session>, app: AppHandle, db: State<Db>) -> AppResult<backup::BackupReport> {
    require_license(&license)?;
    require_session(&session)?;
    backup::force_now(&app, db.inner())
}

#[tauri::command]
pub fn set_backup_enabled(license: State<LicenseState>, session: State<Session>, db: State<Db>, enabled: bool) -> AppResult<Settings> {
    require_license(&license)?;
    require_session(&session)?;
    let conn = db.lock();
    settings_service::set_backup_enabled(&conn, enabled)
}

/// Offline manual range export; business dates interpreted in EAT.
#[tauri::command]
pub fn export_transaction_archive(license: State<LicenseState>, session: State<Session>, app: AppHandle, db: State<Db>, from: String, through: String) -> AppResult<backup::archive_manager::ArchiveResult> {
    require_license(&license)?;
    require_session(&session)?;
    let dir = backup::archive_manager::archive_dir(&app)?;
    backup::archive_manager::export_range(db.inner(), &dir, &from, &through)
}

#[derive(serde::Serialize)]
pub struct ArchiveListing {
    pub directory: String,
    pub automatic_daily: bool,
    pub entries: Vec<backup::archive_manager::ArchiveEntry>,
}

#[tauri::command]
pub fn list_transaction_archives(license: State<LicenseState>, session: State<Session>, app: AppHandle) -> AppResult<ArchiveListing> {
    require_license(&license)?;
    require_session(&session)?;
    let dir = backup::archive_manager::archive_dir(&app)?;
    let entries = backup::archive_manager::list_archives(&dir)?;
    Ok(ArchiveListing {
        directory: dir.to_string_lossy().into_owned(),
        automatic_daily: true,
        entries,
    })
}

#[tauri::command]
pub fn download_transaction_archive(
    license: State<LicenseState>,
    session: State<Session>,
    app: AppHandle,
    filename: String,
) -> AppResult<backup::archive_manager::DownloadedArchive> {
    require_license(&license)?;
    require_session(&session)?;
    use tauri::Manager;
    let archives = backup::archive_manager::archive_dir(&app)?;
    let downloads = app.path().download_dir()
        .map_err(|e| crate::errors::AppError::Internal(format!("Downloads directory unavailable: {e}")))?;
    backup::archive_manager::copy_to_downloads(&archives, &downloads, &filename)
}

#[tauri::command]
pub fn download_transaction_archive_pdf(license: State<LicenseState>, session: State<Session>, app: AppHandle, filename: String) -> AppResult<String> {
    require_license(&license)?;
    require_session(&session)?;
    use tauri::Manager;
    let archives = backup::archive_manager::archive_dir(&app)?;
    let downloads = app.path().download_dir()
        .map_err(|e| crate::errors::AppError::Internal(format!("Downloads unavailable: {e}")))?;
    backup::archive_pdf::save_pdf_to_downloads(&archives, &downloads, &filename)
}
