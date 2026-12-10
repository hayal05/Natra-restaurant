//! Raw materials catalog and purchase (cost) recording.
//!
//! Purchases are independent cost events — not linked to specific
//! cookable dishes — matching 003_raw_materials.sql.

use rusqlite::Connection;

use crate::errors::{AppError, AppResult};
use crate::ids::new_id;
use crate::models::{RawMaterial, RawMaterialPurchase};
use crate::money::Minor;
use crate::services::settings_service;
use crate::sync::{queue::Operation, record_change};

// NOTE (temporary bridge, removed in P1-47): the month-closing lines still
// store the material's OLD integer id until they are converted (P1-34).
// Purchases use the material UUID since migration 021 (P1-31/P1-32).

/// Errors with NotFound unless `raw_material_id` is a live (not deleted) material.
fn ensure_live_material(conn: &Connection, raw_material_id: &str) -> AppResult<()> {
    let found: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM raw_materials WHERE id = ?1 AND deleted_at IS NULL)",
        [raw_material_id],
        |row| row.get(0),
    )?;
    if found {
        Ok(())
    } else {
        Err(AppError::NotFound(format!("raw material {raw_material_id}")))
    }
}

pub fn create_raw_material(conn: &Connection, name: &str, unit: &str) -> AppResult<RawMaterial> {
    let name = name.trim();
    if name.is_empty() {
        return Err(AppError::Validation("raw material name is required".into()));
    }
    let settings = settings_service::get_settings(conn)?;
    let id = new_id();
    let tx = conn.unchecked_transaction()?;
    tx.execute(
        "INSERT INTO raw_materials (id, name, unit, restaurant_id, device_id) VALUES (?1, ?2, ?3, ?4, ?5)",
        rusqlite::params![id, name, unit, settings.restaurant_id, settings.device_id],
    )?;
    record_change(&tx, "raw_materials", &id, Operation::Insert)?;
    let material = tx.query_row("SELECT * FROM raw_materials WHERE id = ?1", [&id], RawMaterial::from_row)?;
    tx.commit()?;
    Ok(material)
}

/// Live materials only (soft-deleted rows are hidden).
pub fn list_raw_materials(conn: &Connection, only_active: bool) -> AppResult<Vec<RawMaterial>> {
    let sql = if only_active {
        "SELECT * FROM raw_materials WHERE deleted_at IS NULL AND is_active = 1 ORDER BY name"
    } else {
        "SELECT * FROM raw_materials WHERE deleted_at IS NULL ORDER BY name"
    };
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map([], RawMaterial::from_row)?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

/// `quantity * unit_cost` in minor units, rounded half away from zero.
/// The quantity is a decimal (kg, L), so this is the one place a purchase
/// total passes through a float; the result is checked to be exactly
/// representable (below 2^53) and is stored as-is in `total_cost`.
fn purchase_total(quantity: f64, unit_cost: Minor) -> AppResult<Minor> {
    let raw = quantity * unit_cost as f64;
    if !raw.is_finite() || raw.abs() >= 9_007_199_254_740_992.0 {
        return Err(AppError::Validation("the amount for this purchase is too large".into()));
    }
    Ok(raw.round() as Minor)
}

/// Record a raw-material purchase. `unit_cost` is in minor units;
/// `total_cost` is computed here (quantity * unit_cost, rounded to a whole
/// minor unit) rather than trusted from the caller.
pub fn record_purchase(
    conn: &Connection,
    raw_material_id: &str,
    quantity: f64,
    unit_cost: Minor,
    supplier: Option<&str>,
    note: Option<&str>,
) -> AppResult<RawMaterialPurchase> {
    if !quantity.is_finite() || quantity <= 0.0 {
        return Err(AppError::Validation("quantity must be greater than zero".into()));
    }
    if unit_cost < 0 {
        return Err(AppError::Validation("unit cost cannot be negative".into()));
    }
    let total_cost = purchase_total(quantity, unit_cost)?;
    ensure_live_material(conn, raw_material_id)?;

    let settings = settings_service::get_settings(conn)?;
    let id = new_id();
    let tx = conn.unchecked_transaction()?;
    tx.execute(
        "INSERT INTO raw_material_purchases
            (id, raw_material_id, quantity, unit_cost, total_cost, supplier, note, restaurant_id, device_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        rusqlite::params![
            id,
            raw_material_id,
            quantity,
            unit_cost,
            total_cost,
            supplier,
            note,
            settings.restaurant_id,
            settings.device_id
        ],
    )?;
    record_change(&tx, "raw_material_purchases", &id, Operation::Insert)?;
    let purchase = tx.query_row(
        "SELECT * FROM raw_material_purchases WHERE id = ?1",
        [&id],
        RawMaterialPurchase::from_row,
    )?;
    tx.commit()?;
    Ok(purchase)
}

/// Live purchases (soft-deleted rows are hidden), newest first; optionally
/// only those of one material (NotFound if that material is unknown/deleted).
pub fn list_purchases(
    conn: &Connection,
    raw_material_id: Option<&str>,
) -> AppResult<Vec<RawMaterialPurchase>> {
    let rows = match raw_material_id {
        Some(material) => {
            ensure_live_material(conn, material)?;
            let mut stmt = conn.prepare(
                "SELECT * FROM raw_material_purchases
                 WHERE deleted_at IS NULL AND raw_material_id = ?1
                 ORDER BY purchase_date DESC, id DESC",
            )?;
            let rows = stmt.query_map([material], RawMaterialPurchase::from_row)?;
            rows.collect::<Result<Vec<_>, _>>()?
        }
        None => {
            let mut stmt = conn.prepare(
                "SELECT * FROM raw_material_purchases WHERE deleted_at IS NULL
                 ORDER BY purchase_date DESC, id DESC",
            )?;
            let rows = stmt.query_map([], RawMaterialPurchase::from_row)?;
            rows.collect::<Result<Vec<_>, _>>()?
        }
    };
    Ok(rows)
}

/// Total raw-material cost in minor units (exact integer sum of the stored
/// `total_cost` values), optionally scoped to a date range (inclusive,
/// formatted 'YYYY-MM-DD' or full datetime strings).
pub fn total_cost(conn: &Connection, from: Option<&str>, to: Option<&str>) -> AppResult<Minor> {
    let total: Option<Minor> = match (from, to) {
        (Some(f), Some(t)) => conn.query_row(
            "SELECT SUM(total_cost) FROM raw_material_purchases WHERE deleted_at IS NULL AND purchase_date BETWEEN ?1 AND ?2",
            [f, t],
            |row| row.get(0),
        )?,
        _ => conn.query_row("SELECT SUM(total_cost) FROM raw_material_purchases WHERE deleted_at IS NULL", [], |row| row.get(0))?,
    };
    Ok(total.unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::migrations;

    fn db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        migrations::run(&conn).unwrap();
        conn
    }

    #[test]
    fn total_cost_is_computed_not_trusted() {
        let conn = db();
        let chicken = create_raw_material(&conn, "Chicken", "kg").unwrap();
        let purchase = record_purchase(&conn, &chicken.id, 2.0, 300, Some("Local Farm"), None).unwrap();
        assert_eq!(purchase.total_cost, 600);

        record_purchase(&conn, &chicken.id, 5.0, 300, None, None).unwrap();
        assert_eq!(total_cost(&conn, None, None).unwrap(), 2100);
    }

    #[test]
    fn rejects_non_positive_quantity() {
        let conn = db();
        let chicken = create_raw_material(&conn, "Chicken", "kg").unwrap();
        let result = record_purchase(&conn, &chicken.id, 0.0, 300, None, None);
        assert!(result.is_err());
    }

    #[test]
    fn purchase_total_is_a_rounded_whole_number_of_minor_units() {
        let conn = db();
        let m = create_raw_material(&conn, "Flour", "kg").unwrap();
        // 2.5 kg at 1.99/kg = 497.5 -> rounds half away from zero to 498
        let p = record_purchase(&conn, &m.id, 2.5, 199, None, None).unwrap();
        assert_eq!((p.unit_cost, p.total_cost), (199, 498));
        // 0.5 kg at 0.03/kg = 1.5 -> 2
        assert_eq!(record_purchase(&conn, &m.id, 0.5, 3, None, None).unwrap().total_cost, 2);
        // stored as integers in the table, summed exactly
        let kinds: String = conn
            .query_row("SELECT typeof(total_cost) || typeof(unit_cost) FROM raw_material_purchases LIMIT 1", [], |r| r.get(0))
            .unwrap();
        assert_eq!(kinds, "integerinteger");
        assert_eq!(total_cost(&conn, None, None).unwrap(), 500);
    }

    #[test]
    fn many_small_purchases_sum_exactly() {
        let conn = db();
        let m = create_raw_material(&conn, "Salt", "kg").unwrap();
        for _ in 0..1000 {
            record_purchase(&conn, &m.id, 1.0, 10, None, None).unwrap(); // 0.10 each
        }
        assert_eq!(total_cost(&conn, None, None).unwrap(), 10_000); // exactly 100.00
    }

    #[test]
    fn negative_unit_cost_and_absurd_totals_are_rejected() {
        let conn = db();
        let m = create_raw_material(&conn, "Oil", "L").unwrap();
        assert!(matches!(record_purchase(&conn, &m.id, 1.0, -1, None, None), Err(AppError::Validation(_))));
        assert!(matches!(record_purchase(&conn, &m.id, 1e300, 100, None, None), Err(AppError::Validation(_))));
        assert!(matches!(record_purchase(&conn, &m.id, f64::NAN, 100, None, None), Err(AppError::Validation(_))));
        assert!(list_purchases(&conn, None).unwrap().is_empty());
    }

    #[test]
    fn material_gets_uuid_sync_columns_and_trimmed_name() {
        let conn = db();
        let m = create_raw_material(&conn, "  Rice ", "kg").unwrap();
        assert_eq!(m.id.len(), 36);
        assert_eq!(m.name, "Rice");
        let s = settings_service::get_settings(&conn).unwrap();
        assert_eq!(m.device_id, s.device_id);
        assert_eq!(m.restaurant_id, s.restaurant_id);
        assert!(m.deleted_at.is_none());
        assert!(matches!(create_raw_material(&conn, "  ", "kg"), Err(AppError::Validation(_))));
    }

    #[test]
    fn materials_list_sorted_filter_active_and_hide_deleted() {
        let conn = db();
        let b = create_raw_material(&conn, "Beans", "kg").unwrap();
        create_raw_material(&conn, "Apples", "kg").unwrap();
        conn.execute("UPDATE raw_materials SET is_active = 0 WHERE id = ?1", [&b.id]).unwrap();
        let names = |only_active| list_raw_materials(&conn, only_active).unwrap().into_iter().map(|m| m.name).collect::<Vec<_>>();
        assert_eq!(names(false), vec!["Apples", "Beans"]);
        assert_eq!(names(true), vec!["Apples"]);
        conn.execute("UPDATE raw_materials SET deleted_at = datetime('now') WHERE id = ?1", [&b.id]).unwrap();
        assert_eq!(names(false), vec!["Apples"]);
    }

    #[test]
    fn purchase_gets_a_uuid_the_material_uuid_and_sync_columns() {
        let conn = db();
        let a = create_raw_material(&conn, "Chicken", "kg").unwrap();
        let p = record_purchase(&conn, &a.id, 2.0, 300, Some("Abe"), Some("fresh")).unwrap();
        assert_eq!(p.id.len(), 36);
        assert_eq!(p.raw_material_id, a.id);
        assert_eq!((p.supplier.as_deref(), p.note.as_deref()), (Some("Abe"), Some("fresh")));
        let s = settings_service::get_settings(&conn).unwrap();
        assert_eq!(p.device_id, s.device_id);
        assert_eq!(p.restaurant_id, s.restaurant_id);
        assert!(p.deleted_at.is_none());
        let q = record_purchase(&conn, &a.id, 1.0, 100, None, None).unwrap();
        assert_ne!(p.id, q.id);
    }

    #[test]
    fn purchases_are_listed_per_material_newest_first() {
        let conn = db();
        let a = create_raw_material(&conn, "Chicken", "kg").unwrap();
        let b = create_raw_material(&conn, "Oil", "L").unwrap();
        let old = record_purchase(&conn, &a.id, 2.0, 300, None, None).unwrap();
        let new = record_purchase(&conn, &a.id, 1.0, 500, None, None).unwrap();
        record_purchase(&conn, &b.id, 1.0, 1000, None, None).unwrap();
        conn.execute("UPDATE raw_material_purchases SET purchase_date = '2026-01-01 00:00:00' WHERE id = ?1", [&old.id]).unwrap();
        conn.execute("UPDATE raw_material_purchases SET purchase_date = '2026-02-01 00:00:00' WHERE id = ?1", [&new.id]).unwrap();
        assert_eq!(list_purchases(&conn, None).unwrap().len(), 3);
        let only_a = list_purchases(&conn, Some(&a.id)).unwrap();
        assert_eq!(only_a.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(), vec![new.id.as_str(), old.id.as_str()]);
        assert!(only_a.iter().all(|p| p.raw_material_id == a.id));
    }

    #[test]
    fn deleted_purchases_are_hidden_and_not_counted() {
        let conn = db();
        let a = create_raw_material(&conn, "Chicken", "kg").unwrap();
        let keep = record_purchase(&conn, &a.id, 2.0, 300, None, None).unwrap();
        let gone = record_purchase(&conn, &a.id, 5.0, 300, None, None).unwrap();
        assert_eq!(total_cost(&conn, None, None).unwrap(), 2100);
        conn.execute("UPDATE raw_material_purchases SET deleted_at = datetime('now') WHERE id = ?1", [&gone.id]).unwrap();
        assert_eq!(total_cost(&conn, None, None).unwrap(), 600);
        assert_eq!(total_cost(&conn, Some("2000-01-01"), Some("2100-01-01")).unwrap(), 600);
        let all = list_purchases(&conn, None).unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].id, keep.id);
        assert_eq!(list_purchases(&conn, Some(&a.id)).unwrap().len(), 1);
    }

    #[test]
    fn total_cost_can_be_limited_to_a_date_range() {
        let conn = db();
        let a = create_raw_material(&conn, "Chicken", "kg").unwrap();
        let first = record_purchase(&conn, &a.id, 1.0, 1000, None, None).unwrap();
        let second = record_purchase(&conn, &a.id, 1.0, 2000, None, None).unwrap();
        conn.execute("UPDATE raw_material_purchases SET purchase_date = '2026-01-15 00:00:00' WHERE id = ?1", [&first.id]).unwrap();
        conn.execute("UPDATE raw_material_purchases SET purchase_date = '2026-03-15 00:00:00' WHERE id = ?1", [&second.id]).unwrap();
        assert_eq!(total_cost(&conn, Some("2026-01-01"), Some("2026-02-01")).unwrap(), 1000);
        assert_eq!(total_cost(&conn, Some("2026-01-01"), Some("2026-12-31")).unwrap(), 3000);
        assert_eq!(total_cost(&conn, Some("2027-01-01"), Some("2027-12-31")).unwrap(), 0);
    }

    #[test]
    fn unknown_or_deleted_material_is_not_found() {
        let conn = db();
        let m = create_raw_material(&conn, "Salt", "kg").unwrap();
        assert!(matches!(record_purchase(&conn, "missing", 1.0, 100, None, None), Err(AppError::NotFound(_))));
        assert!(matches!(list_purchases(&conn, Some("missing")), Err(AppError::NotFound(_))));
        conn.execute("UPDATE raw_materials SET deleted_at = datetime('now') WHERE id = ?1", [&m.id]).unwrap();
        assert!(matches!(record_purchase(&conn, &m.id, 1.0, 100, None, None), Err(AppError::NotFound(_))));
    }
}
