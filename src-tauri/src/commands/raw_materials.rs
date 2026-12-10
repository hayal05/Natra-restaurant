//! Tauri commands for raw materials & purchase (cost) recording.

use tauri::State;
use crate::license::gate::require_license;
use crate::license::state::LicenseState;
use crate::session::{require_session, Session};

use crate::database::Db;
use crate::errors::AppResult;
use crate::models::{RawMaterial, RawMaterialPurchase};
use crate::money::Minor;
use crate::services::raw_material_service;

#[tauri::command]
pub fn create_raw_material(license: State<LicenseState>, session: State<Session>, db: State<Db>, name: String, unit: String) -> AppResult<RawMaterial> {
    require_license(&license)?;
    require_session(&session)?;
    let conn = db.lock();
    raw_material_service::create_raw_material(&conn, &name, &unit)
}

#[tauri::command]
pub fn list_raw_materials(license: State<LicenseState>, session: State<Session>, db: State<Db>, only_active: bool) -> AppResult<Vec<RawMaterial>> {
    require_license(&license)?;
    require_session(&session)?;
    let conn = db.lock();
    raw_material_service::list_raw_materials(&conn, only_active)
}

/// Record a purchase. `total_cost` is computed server-side from
/// quantity * unit_cost — never trusted from the frontend. `unit_cost`
/// is in minor units (e.g. 2.50 -> 250).
#[tauri::command]
pub fn record_purchase(
    license: State<LicenseState>,
    session: State<Session>,
    db: State<Db>,
    raw_material_id: String,
    quantity: f64,
    unit_cost: Minor,
    supplier: Option<String>,
    note: Option<String>,
) -> AppResult<RawMaterialPurchase> {
    require_license(&license)?;
    require_session(&session)?;
    let conn = db.lock();
    raw_material_service::record_purchase(
        &conn,
        &raw_material_id,
        quantity,
        unit_cost,
        supplier.as_deref(),
        note.as_deref(),
    )
}

#[tauri::command]
pub fn list_purchases(
    license: State<LicenseState>,
    session: State<Session>,
    db: State<Db>,
    raw_material_id: Option<String>,
) -> AppResult<Vec<RawMaterialPurchase>> {
    require_license(&license)?;
    require_session(&session)?;
    let conn = db.lock();
    raw_material_service::list_purchases(&conn, raw_material_id.as_deref())
}

/// Total raw-material cost, optionally scoped to a date range
/// (inclusive, 'YYYY-MM-DD' or full datetime strings).
#[tauri::command]
pub fn raw_material_total_cost(
    license: State<LicenseState>,
    session: State<Session>,
    db: State<Db>,
    from: Option<String>,
    to: Option<String>,
) -> AppResult<Minor> {
    require_license(&license)?;
    require_session(&session)?;
    let conn = db.lock();
    raw_material_service::total_cost(&conn, from.as_deref(), to.as_deref())
}
