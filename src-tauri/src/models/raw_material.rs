use rusqlite::Row;
use serde::{Deserialize, Serialize};

use crate::errors::{AppError, AppResult};
use crate::money::Minor;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RawMaterial {
    /// UUIDv7 string (since migration 020).
    pub id: String,
    pub name: String,
    pub unit: String,
    pub is_active: bool,
    pub created_at: String,
    pub updated_at: String,
    pub restaurant_id: Option<String>,
    pub device_id: Option<String>,
    /// Soft delete marker; deleted materials are hidden from lists.
    pub deleted_at: Option<String>,
}

impl RawMaterial {
    pub fn from_row(row: &Row) -> rusqlite::Result<Self> {
        Ok(RawMaterial {
            id: row.get("id")?,
            name: row.get("name")?,
            unit: row.get("unit")?,
            is_active: row.get("is_active")?,
            created_at: row.get("created_at")?,
            updated_at: row.get("updated_at")?,
            restaurant_id: row.get("restaurant_id")?,
            device_id: row.get("device_id")?,
            deleted_at: row.get("deleted_at")?,
        })
    }
}

/// A single raw-material purchase — an independent cost event, not
/// linked to any specific sale or dish (see 003_raw_materials.sql).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RawMaterialPurchase {
    /// UUIDv7 string (since migration 021).
    pub id: String,
    /// The material's UUID (`raw_materials.id`).
    pub raw_material_id: String,
    pub quantity: f64,
    /// Minor units per unit of quantity (integer money).
    pub unit_cost: Minor,
    /// Minor units; stored separately from `unit_cost`, never re-derived.
    pub total_cost: Minor,
    pub supplier: Option<String>,
    pub purchase_date: String,
    pub note: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub restaurant_id: Option<String>,
    pub device_id: Option<String>,
    /// Soft delete marker; deleted purchases are hidden and not counted.
    pub deleted_at: Option<String>,
}

impl RawMaterialPurchase {
    pub fn from_row(row: &Row) -> rusqlite::Result<Self> {
        Ok(RawMaterialPurchase {
            id: row.get("id")?,
            raw_material_id: row.get("raw_material_id")?,
            quantity: row.get("quantity")?,
            unit_cost: row.get("unit_cost")?,
            total_cost: row.get("total_cost")?,
            supplier: row.get("supplier")?,
            purchase_date: row.get("purchase_date")?,
            note: row.get("note")?,
            created_at: row.get("created_at")?,
            updated_at: row.get("updated_at")?,
            restaurant_id: row.get("restaurant_id")?,
            device_id: row.get("device_id")?,
            deleted_at: row.get("deleted_at")?,
        })
    }

    /// quantity/unit_cost must be positive, and total_cost should agree
    /// with quantity * unit_cost so reports stay trustworthy.
    pub fn validate(&self) -> AppResult<()> {
        if self.quantity <= 0.0 {
            return Err(AppError::Validation("quantity must be greater than zero".into()));
        }
        if self.unit_cost < 0 {
            return Err(AppError::Validation("unit cost cannot be negative".into()));
        }
        // total_cost is the rounded product (see `raw_material_service::purchase_total`);
        // one minor unit of slack covers rounding of the stored value.
        let expected = self.quantity * self.unit_cost as f64;
        if (self.total_cost as f64 - expected).abs() > 1.0 {
            return Err(AppError::Validation(format!(
                "total_cost ({}) does not match quantity * unit_cost ({:.2})",
                self.total_cost, expected
            )));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_purchase() -> RawMaterialPurchase {
        RawMaterialPurchase {
            id: "0190-purchase".into(),
            raw_material_id: "0190-material".into(),
            quantity: 2.0,
            unit_cost: 300,
            total_cost: 600,
            supplier: None,
            purchase_date: "2026-10-05 00:00:00".into(),
            note: None,
            created_at: "".into(),
            updated_at: "".into(),
            restaurant_id: None,
            device_id: None,
            deleted_at: None,
        }
    }

    #[test]
    fn matching_total_is_valid_and_a_mismatch_is_rejected() {
        assert!(base_purchase().validate().is_ok());
        let mut p = base_purchase();
        p.total_cost = 700;
        assert!(p.validate().is_err());
    }

    #[test]
    fn ids_are_strings_and_serialise_as_strings() {
        let json = serde_json::to_value(base_purchase()).unwrap();
        assert_eq!(json["id"], "0190-purchase");
        assert_eq!(json["raw_material_id"], "0190-material");
        assert!(json["deleted_at"].is_null());
    }

    #[test]
    fn from_row_reads_uuid_columns_and_sync_columns() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON").unwrap();
        crate::database::migrations::run(&conn).unwrap();
        conn.execute("INSERT INTO raw_materials(id, name, unit) VALUES ('m-1', 'Oil', 'L')", []).unwrap();
        conn.execute(
            "INSERT INTO raw_material_purchases(id, raw_material_id, quantity, unit_cost, total_cost, supplier, restaurant_id, device_id)
             VALUES ('p-1', 'm-1', 2, 300, 600, 'Abe', 'r1', 'd1')",
            [],
        )
        .unwrap();
        let p = conn
            .query_row("SELECT * FROM raw_material_purchases WHERE id = 'p-1'", [], RawMaterialPurchase::from_row)
            .unwrap();
        assert_eq!((p.id.as_str(), p.raw_material_id.as_str()), ("p-1", "m-1"));
        assert_eq!(p.supplier.as_deref(), Some("Abe"));
        assert_eq!((p.unit_cost, p.total_cost), (300, 600));
        assert_eq!((p.restaurant_id.as_deref(), p.device_id.as_deref()), (Some("r1"), Some("d1")));
        assert!(p.deleted_at.is_none());
    }
}
