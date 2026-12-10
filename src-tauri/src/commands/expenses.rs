//! Tauri commands for expenses and the profit summary.

use tauri::State;
use crate::license::gate::require_license;
use crate::license::state::LicenseState;
use crate::session::{require_session, Session};

use crate::database::Db;
use crate::errors::AppResult;
use crate::models::Expense;
use crate::money::Minor;
use crate::services::financial_service::{self, ProfitSummary};

/// `amount` is in minor units (e.g. 4.50 -> 450); must be greater than zero.
#[tauri::command]
pub fn create_expense(
    license: State<LicenseState>,
    session: State<Session>,
    db: State<Db>,
    category: String,
    description: Option<String>,
    amount: Minor,
    expense_date: Option<String>,
    note: Option<String>,
) -> AppResult<Expense> {
    require_license(&license)?;
    require_session(&session)?;
    let conn = db.lock();
    financial_service::create_expense(
        &conn,
        &category,
        description.as_deref(),
        amount,
        expense_date.as_deref(),
        note.as_deref(),
    )
}

#[tauri::command]
pub fn list_expenses(license: State<LicenseState>, session: State<Session>, db: State<Db>, from: Option<String>, to: Option<String>) -> AppResult<Vec<Expense>> {
    require_license(&license)?;
    require_session(&session)?;
    let conn = db.lock();
    financial_service::list_expenses(&conn, from.as_deref(), to.as_deref())
}

/// Full profit formula (sales - ready-made costs - raw-material costs
/// - other expenses), optionally scoped to a date range. Every amount in
/// the result is in minor units.
#[tauri::command]
pub fn calculate_profit(license: State<LicenseState>, session: State<Session>, db: State<Db>, from: Option<String>, to: Option<String>) -> AppResult<ProfitSummary> {
    require_license(&license)?;
    require_session(&session)?;
    let conn = db.lock();
    financial_service::calculate_profit(&conn, from.as_deref(), to.as_deref())
}
