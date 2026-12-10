use rusqlite::Row;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Waiter {
    /// UUIDv7 string (since migration 017).
    pub id: String,
    pub full_name: String,
    pub phone: Option<String>,
    pub profile_photo: Option<String>,
    pub is_active: bool,
    pub created_at: String,
    pub updated_at: String,
    // Sync columns. Rows from before the sync work have restaurant_id/device_id = None.
    pub restaurant_id: Option<String>,
    pub device_id: Option<String>,
    /// Soft delete marker; deleted waiters are hidden from lists.
    pub deleted_at: Option<String>,
}

impl Waiter {
    pub fn from_row(row: &Row) -> rusqlite::Result<Self> {
        Ok(Waiter {
            id: row.get("id")?,
            full_name: row.get("full_name")?,
            phone: row.get("phone")?,
            profile_photo: row.get("profile_photo")?,
            is_active: row.get("is_active")?,
            created_at: row.get("created_at")?,
            updated_at: row.get("updated_at")?,
            restaurant_id: row.get("restaurant_id")?,
            device_id: row.get("device_id")?,
            deleted_at: row.get("deleted_at")?,
        })
    }
}
