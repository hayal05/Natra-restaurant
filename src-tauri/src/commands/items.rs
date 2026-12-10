//! Tauri commands for the categories & item catalog.

use tauri::State;
use crate::license::gate::require_license;
use crate::license::state::LicenseState;
use crate::session::{require_session, Session};

use crate::database::Db;
use crate::errors::AppResult;
use crate::models::{Category, Item};
use crate::money::Minor;
use crate::services::inventory_service::{self, ItemFilter, NewItem};

// ── Categories ──────────────────────────────────────────────

#[tauri::command]
pub fn create_category(
    license: State<LicenseState>,
    session: State<Session>,
    db: State<Db>,
    name: String,
    description: Option<String>,
) -> AppResult<Category> {
    require_license(&license)?;
    require_session(&session)?;
    let conn = db.lock();
    inventory_service::create_category(&conn, &name, description.as_deref())
}

#[tauri::command]
pub fn list_categories(license: State<LicenseState>, session: State<Session>, db: State<Db>) -> AppResult<Vec<Category>> {
    require_license(&license)?;
    require_session(&session)?;
    let conn = db.lock();
    inventory_service::list_categories(&conn)
}

// ── Items ──────────────────────────────────────────────

#[tauri::command]
pub fn create_item(license: State<LicenseState>, session: State<Session>, db: State<Db>, new_item: NewItem) -> AppResult<Item> {
    require_license(&license)?;
    require_session(&session)?;
    let conn = db.lock();
    inventory_service::create_item(&conn, new_item)
}

#[tauri::command]
pub fn list_items(license: State<LicenseState>, session: State<Session>, db: State<Db>, filter: ItemFilter) -> AppResult<Vec<Item>> {
    require_license(&license)?;
    require_session(&session)?;
    let conn = db.lock();
    inventory_service::list_items(&conn, filter)
}

#[tauri::command]
pub fn set_item_active(license: State<LicenseState>, session: State<Session>, db: State<Db>, item_id: String, is_active: bool) -> AppResult<()> {
    require_license(&license)?;
    require_session(&session)?;
    let conn = db.lock();
    inventory_service::set_item_active(&conn, &item_id, is_active)
}

#[tauri::command]
pub fn update_item_pricing(
    license: State<LicenseState>,
    session: State<Session>,
    db: State<Db>,
    item_id: String,
    selling_price: Minor,
    purchase_cost: Option<Minor>,
) -> AppResult<Item> {
    require_license(&license)?;
    require_session(&session)?;
    let conn = db.lock();
    inventory_service::update_item_pricing(&conn, &item_id, selling_price, purchase_cost)
}
