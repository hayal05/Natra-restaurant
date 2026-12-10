use rusqlite::Row;
use serde::{Deserialize, Serialize};

/// Single-row application settings (id is always 1 — enforced by a DB
/// CHECK constraint). Includes first-run/init state and the
/// per-device sync switch (connection details are added in P3-05).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Settings {
    pub id: i64,
    pub restaurant_name: String,
    pub currency: String,
    /// Minor units per major unit (100 = two decimals). See `crate::money`.
    pub currency_scale: i64,
    /// Permanent random id of this installation (UUIDv7). `None` only until
    /// `settings_service::ensure_device_id` runs at startup.
    pub device_id: Option<String>,
    /// Id shared by every device of this restaurant (UUIDv7). Set at first-run
    /// setup; `None` on a database that has not been initialized yet.
    pub restaurant_id: Option<String>,
    pub is_initialized: bool,
    pub sync_enabled: bool,
    pub backup_enabled: bool,
    pub created_at: String,
    pub updated_at: String,
}

impl Settings {
    pub fn from_row(row: &Row) -> rusqlite::Result<Self> {
        Ok(Settings {
            id: row.get("id")?,
            restaurant_name: row.get("restaurant_name")?,
            currency: row.get("currency")?,
            currency_scale: row.get("currency_scale")?,
            device_id: row.get("device_id")?,
            restaurant_id: row.get("restaurant_id")?,
            is_initialized: row.get("is_initialized")?,
            sync_enabled: row.get("sync_enabled")?,
            backup_enabled: row.get("backup_enabled")?,
            created_at: row.get("created_at")?,
            updated_at: row.get("updated_at")?,
        })
    }
}
