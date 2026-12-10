//! Tauri command for the dashboard page: a single aggregated summary.

use tauri::State;
use crate::license::gate::require_license;
use crate::license::state::LicenseState;
use crate::session::{require_session, Session};

use crate::database::Db;
use crate::errors::AppResult;
use crate::services::dashboard_service::{self, DashboardSummary};

#[tauri::command]
pub fn dashboard_summary(license: State<LicenseState>, session: State<Session>, db: State<Db>) -> AppResult<DashboardSummary> {
    require_license(&license)?;
    require_session(&session)?;
    let conn = db.lock();
    dashboard_service::summary(&conn)
}
