use rusqlite::Row;
use serde::{Deserialize, Serialize};

use crate::errors::{AppError, AppResult};
use crate::money::Minor;

/// An "other" operating expense (rent, utilities, salaries, etc.),
/// recorded independently of sales and raw materials.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Expense {
    /// UUIDv7 string (since migration 023).
    pub id: String,
    pub category: String,
    pub description: Option<String>,
    /// Minor units (integer money, see `crate::money`).
    pub amount: Minor,
    pub expense_date: String,
    pub note: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub restaurant_id: Option<String>,
    pub device_id: Option<String>,
    /// Soft delete marker; deleted expenses are hidden everywhere.
    pub deleted_at: Option<String>,
}

impl Expense {
    pub fn from_row(row: &Row) -> rusqlite::Result<Self> {
        Ok(Expense {
            id: row.get("id")?,
            category: row.get("category")?,
            description: row.get("description")?,
            amount: row.get("amount")?,
            expense_date: row.get("expense_date")?,
            note: row.get("note")?,
            created_at: row.get("created_at")?,
            updated_at: row.get("updated_at")?,
            restaurant_id: row.get("restaurant_id")?,
            device_id: row.get("device_id")?,
            deleted_at: row.get("deleted_at")?,
        })
    }

    pub fn validate(&self) -> AppResult<()> {
        if self.category.trim().is_empty() {
            return Err(AppError::Validation("expense category is required".into()));
        }
        if self.amount <= 0 {
            return Err(AppError::Validation("expense amount must be greater than zero".into()));
        }
        Ok(())
    }
}
