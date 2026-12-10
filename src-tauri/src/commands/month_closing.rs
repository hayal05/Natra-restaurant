use serde::Serialize;
use tauri::State;
use crate::license::gate::require_license;
use crate::license::state::LicenseState;
use crate::session::{require_session, Session};
use crate::database::Db;
use crate::errors::AppResult;
use crate::services::month_closing_service::{self, ClosingState, MaterialBalance};

#[derive(Serialize)]
pub struct ClosingView {
    pub month: String,
    pub status: String,
    pub materials: Vec<MaterialBalance>,
    pub remaining: Vec<(String, Option<f64>)>,
}

#[tauri::command]
pub fn get_material_month_closing(license: State<LicenseState>, session: State<Session>, db: State<Db>, month: String) -> AppResult<ClosingView> {
    require_license(&license)?;
    require_session(&session)?;
    use rusqlite::OptionalExtension;
    let conn = db.lock();
    let materials = month_closing_service::preview(&conn, &month)?;
    let record: Option<(String,String)> = conn.query_row(
        "SELECT id,status FROM raw_material_month_closings WHERE period_month=?1 AND deleted_at IS NULL",
        [&month], |r| Ok((r.get(0)?,r.get(1)?))
    ).optional()?;
    let mut remaining = Vec::new();
    if let Some((id,_)) = record.as_ref() {
        let mut stmt = conn.prepare("SELECT raw_material_id,remaining_quantity FROM raw_material_month_closing_lines WHERE closing_id=?1 AND deleted_at IS NULL")?;
        remaining = stmt.query_map([id.as_str()], |r| Ok((r.get(0)?,r.get(1)?)))?
            .collect::<Result<Vec<_>,_>>()?;
    }
    Ok(ClosingView {
        month,
        status: record.map(|(_,status)|status).unwrap_or_else(||"new".into()),
        materials, remaining,
    })
}

#[tauri::command]
pub fn save_material_month_draft(license: State<LicenseState>, session: State<Session>, db: State<Db>, month: String, remaining: Vec<(String,f64)>) -> AppResult<ClosingState> {
    require_license(&license)?;
    require_session(&session)?;
    month_closing_service::save_draft(&mut db.lock(), &month, &remaining)
}

#[tauri::command]
pub fn close_material_month(license: State<LicenseState>, session: State<Session>, db: State<Db>, month: String) -> AppResult<ClosingState> {
    require_license(&license)?;
    require_session(&session)?;
    month_closing_service::close_month(&mut db.lock(), &month)
}

#[tauri::command]
pub fn reopen_material_month(license: State<LicenseState>, session: State<Session>, db: State<Db>, month: String, reason: String) -> AppResult<()> {
    require_license(&license)?;
    require_session(&session)?;
    month_closing_service::reopen_month(&mut db.lock(), &month, &reason)
}
