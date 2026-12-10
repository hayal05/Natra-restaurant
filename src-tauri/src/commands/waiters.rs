//! Tauri commands for waiter management & receivables.
use tauri::State;
use crate::license::gate::require_license;
use crate::license::state::LicenseState;
use crate::session::{require_session, Session};
use crate::database::Db;
use crate::errors::AppResult;
use crate::models::{Sale, SaleItem, Waiter};
use crate::services::waiter_service::{self, WaiterReceivable};

#[tauri::command]
pub fn create_waiter(license: State<LicenseState>, session: State<Session>, db: State<Db>, full_name: String, phone: Option<String>, profile_photo: Option<String>) -> AppResult<Waiter> {
    require_license(&license)?;
    require_session(&session)?;
    let conn = db.lock();
    waiter_service::create_waiter(&conn, &full_name, phone.as_deref(), profile_photo.as_deref())
}

#[tauri::command]
pub fn list_waiters(license: State<LicenseState>, session: State<Session>, db: State<Db>, only_active: bool) -> AppResult<Vec<Waiter>> {
    require_license(&license)?;
    require_session(&session)?;
    let conn = db.lock();
    waiter_service::list_waiters(&conn, only_active)
}

#[tauri::command]
pub fn set_waiter_active(license: State<LicenseState>, session: State<Session>, db: State<Db>, waiter_id: String, is_active: bool) -> AppResult<()> {
    require_license(&license)?;
    require_session(&session)?;
    let conn = db.lock();
    waiter_service::set_waiter_active(&conn, &waiter_id, is_active)
}

#[tauri::command]
pub fn list_waiter_receivables(license: State<LicenseState>, session: State<Session>, db: State<Db>) -> AppResult<Vec<WaiterReceivable>> {
    require_license(&license)?;
    require_session(&session)?;
    let conn = db.lock();
    waiter_service::list_receivables(&conn)
}

/// The sales a waiter's current receivable is made up of — same rows the
/// dashboard's receivable total is summed from, so "view sources" always
/// matches the number shown next to it.
#[tauri::command]
pub fn list_waiter_receivable_sales(license: State<LicenseState>, session: State<Session>, db: State<Db>, waiter_id: String) -> AppResult<Vec<Sale>> {
    require_license(&license)?;
    require_session(&session)?;
    let conn = db.lock();
    waiter_service::list_receivable_sales(&conn, &waiter_id)
}

/// The individual items behind a waiter's current receivable — same rows
/// `list_waiter_receivable_sales` sums, broken down to item/unit-price
/// level for the "view sources" popup.
#[tauri::command]
pub fn list_waiter_receivable_sale_items(license: State<LicenseState>, session: State<Session>, db: State<Db>, waiter_id: String) -> AppResult<Vec<SaleItem>> {
    require_license(&license)?;
    require_session(&session)?;
    let conn = db.lock();
    waiter_service::list_receivable_sale_items(&conn, &waiter_id)
}

#[tauri::command]
pub fn settle_waiter(license: State<LicenseState>, session: State<Session>, db: State<Db>, waiter_id: String) -> AppResult<usize> {
    require_license(&license)?;
    require_session(&session)?;
    let conn = db.lock();
    waiter_service::settle_waiter(&conn, &waiter_id)
}
