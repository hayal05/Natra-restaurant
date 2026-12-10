//! Month-end raw-material valuation preview. No writes: Task 3 owns closing lifecycle.
//! Purchases are filtered on Ethiopia-local calendar boundaries, stored as UTC SQLite strings.
//!
//! Values are integer minor units (`Minor`); quantities stay decimal (kg, L).
//! A closing value is `round(available_value * remaining / available_quantity)`,
//! so a full count keeps the exact available value and nothing drifts when
//! values carry from month to month.
use chrono::{Datelike, FixedOffset, NaiveDate, TimeZone};
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::{HashMap, HashSet};
use crate::database::transactions::with_transaction;
use serde::Serialize;
use crate::errors::{AppError, AppResult};
use crate::ids::new_id;
use crate::money::Minor;
use crate::services::settings_service;
use crate::sync::{queue::Operation, record_change};

const EPS: f64 = 0.000001;

#[derive(Debug, Clone, Serialize)]
pub struct MaterialBalance {
    pub raw_material_id: String,
    pub name: String,
    pub unit: String,
    pub opening_quantity: f64,
    pub opening_value: Minor,
    pub purchased_quantity: f64,
    pub purchased_value: Minor,
    pub available_quantity: f64,
    pub available_value: Minor,
    /// Minor units per unit of quantity (a rate, so it may have fractions).
    pub weighted_unit_cost: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ValuedClosing {
    pub raw_material_id: String,
    pub opening_quantity: f64,
    pub opening_value: Minor,
    pub purchased_quantity: f64,
    pub purchased_value: Minor,
    pub remaining_quantity: f64,
    pub closing_value: Minor,
    pub consumed_value: Minor,
}

fn period(month: &str) -> AppResult<(NaiveDate, NaiveDate)> {
    let day = NaiveDate::parse_from_str(month, "%Y-%m-%d")
        .map_err(|_| AppError::Validation("month must be YYYY-MM-01".into()))?;
    if day.day() != 1 { return Err(AppError::Validation("month must be first day".into())); }
    let next = if day.month() == 12 {
        NaiveDate::from_ymd_opt(day.year() + 1, 1, 1)
    } else {
        NaiveDate::from_ymd_opt(day.year(), day.month() + 1, 1)
    }.ok_or_else(|| AppError::Validation("invalid month".into()))?;
    Ok((day, next))
}

fn utc_start(day: NaiveDate) -> String {
    let east = FixedOffset::east_opt(3 * 3600).unwrap();
    east.from_local_datetime(&day.and_hms_opt(0, 0, 0).unwrap())
        .single().unwrap().with_timezone(&chrono::Utc)
        .format("%Y-%m-%d %H:%M:%S").to_string()
}

/// Reads the immediately preceding *closed* month. If the previous month has
/// a draft closing, refuse to compute a misleading opening stock. The first
/// month in a ledger legitimately starts with zero opening stock.
pub fn preview(conn: &Connection, month: &str) -> AppResult<Vec<MaterialBalance>> {
    let (start, next) = period(month)?;
    let previous = start.pred_opt().ok_or_else(|| AppError::Validation("invalid preceding month".into()))?;
    let previous_key = previous.with_day(1).unwrap().format("%Y-%m-%d").to_string();
    let previous_closing: Option<(String, String)> = conn.query_row(
        "SELECT id,status FROM raw_material_month_closings WHERE period_month=?1 AND deleted_at IS NULL",
        [&previous_key], |r| Ok((r.get(0)?,r.get(1)?)),
    ).optional()?;
    if let Some((_, status)) = &previous_closing {
        if status != "closed" {
            return Err(AppError::Validation("previous month must be closed before carry-forward".into()));
        }
    }
    let mut stmt = conn.prepare(
        "SELECT m.id,m.name,m.unit,           COALESCE(l.remaining_quantity,0),COALESCE(l.closing_value,0),           COALESCE(SUM(p.quantity),0),COALESCE(SUM(p.total_cost),0)          FROM raw_materials m          LEFT JOIN raw_material_month_closing_lines l ON l.raw_material_id=m.id AND l.closing_id=?1 AND l.deleted_at IS NULL          LEFT JOIN raw_material_purchases p ON p.raw_material_id=m.id              AND p.deleted_at IS NULL AND p.purchase_date >= ?2 AND p.purchase_date < ?3          WHERE m.deleted_at IS NULL          GROUP BY m.id,m.name,m.unit,l.remaining_quantity,l.closing_value ORDER BY m.name"
    )?;
    let prev_id: Option<String> = previous_closing.map(|(id, _)| id);
    let start_utc = utc_start(start);
    let next_utc = utc_start(next);
    let rows = stmt.query_map(params![prev_id, start_utc, next_utc], |r| {
        let oq: f64 = r.get(3)?;
        let ov: Minor = r.get(4)?;
        let pq: f64 = r.get(5)?;
        let pv: Minor = r.get(6)?;
        let aq = oq + pq;
        let av = ov.checked_add(pv).ok_or(rusqlite::Error::IntegralValueOutOfRange(6, pv))?;
        Ok(MaterialBalance {
            raw_material_id: r.get(0)?, name: r.get(1)?, unit: r.get(2)?,
            opening_quantity: oq, opening_value: ov,
            purchased_quantity: pq, purchased_value: pv,
            available_quantity: aq, available_value: av,
            weighted_unit_cost: if aq > EPS { av as f64 / aq } else { 0.0 },
        })
    })?;
    Ok(rows.collect::<Result<Vec<_>,_>>()?)
}

/// Apply user-entered remaining quantity. Computes the value retained and
/// material cost consumed, without counting carry-forward as a new purchase.
pub fn value_remaining(b: &MaterialBalance, remaining: f64) -> AppResult<ValuedClosing> {
    if !remaining.is_finite() || remaining < 0.0 || remaining > b.available_quantity + EPS {
        return Err(AppError::Validation(format!("invalid remaining quantity for {}", b.name)));
    }
    let qty = remaining.min(b.available_quantity);
    let value: Minor = if (qty - b.available_quantity).abs() < EPS {
        b.available_value
    } else {
        // available_quantity > qty >= 0 here, so the division is safe.
        let v = (b.available_value as f64 * qty / b.available_quantity).round();
        if !v.is_finite() || v.abs() >= 9_007_199_254_740_992.0 {
            return Err(AppError::Validation(format!("value too large for {}", b.name)));
        }
        (v as Minor).clamp(0, b.available_value)
    };
    Ok(ValuedClosing {
        raw_material_id: b.raw_material_id.clone(),
        opening_quantity: b.opening_quantity, opening_value: b.opening_value,
        purchased_quantity: b.purchased_quantity, purchased_value: b.purchased_value,
        remaining_quantity: qty, closing_value: value,
        consumed_value: b.available_value.saturating_sub(value).max(0),
    })
}


#[derive(Debug, Clone, Serialize)]
pub struct ClosingState {
    pub month: String,
    pub status: String,
    pub lines: Vec<ValuedClosing>,
}

fn latest_closing(conn: &Connection) -> AppResult<Option<(String, String)>> {
    Ok(conn.query_row(
        "SELECT period_month,status FROM raw_material_month_closings WHERE deleted_at IS NULL ORDER BY period_month DESC LIMIT 1",
        [], |r| Ok((r.get(0)?, r.get(1)?)),
    ).optional()?)
}

fn existing_closing(conn: &Connection, month: &str) -> AppResult<Option<(String, String)>> {
    Ok(conn.query_row(
        "SELECT id,status FROM raw_material_month_closings WHERE period_month=?1 AND deleted_at IS NULL",
        [month], |r| Ok((r.get(0)?, r.get(1)?)),
    ).optional()?)
}

fn check_sequence(conn: &Connection, month: &str) -> AppResult<()> {
    let (start, _) = period(month)?;
    let earliest: Option<String> = conn.query_row(
        "SELECT MIN(period_month) FROM raw_material_month_closings WHERE deleted_at IS NULL", [], |r| r.get(0)
    )?;
    if let Some(first) = earliest {
        if month < first.as_str() {
            return Err(AppError::Validation("cannot insert a month before the existing closing history".into()));
        }
    }
    // No gaps are allowed once the ledger begins.
    if let Some((latest, _)) = latest_closing(conn)? {
        if month > latest.as_str() {
            let (last, next) = period(&latest)?;
            let _ = last;
            let expected = next.format("%Y-%m-%d").to_string();
            if month != expected {
                return Err(AppError::Validation("close months consecutively without gaps".into()));
            }
        }
    }
    // An immediately preceding month, if recorded, must be closed.
    let previous = start.pred_opt().ok_or_else(|| AppError::Validation("invalid month".into()))?;
    let key = previous.with_day(1).unwrap().format("%Y-%m-%d").to_string();
    if let Some((_, status)) = existing_closing(conn, &key)? {
        if status != "closed" {
            return Err(AppError::Validation("close the preceding month first".into()));
        }
    }
    Ok(())
}

/// A material deleted after a draft was saved must not stay in that draft.
fn retire_lines_of_deleted_materials(conn: &Connection, closing_id: &str) -> AppResult<()> {
    conn.execute(
        "UPDATE raw_material_month_closing_lines SET deleted_at=datetime('now') WHERE closing_id=?1 AND deleted_at IS NULL AND raw_material_id IN (SELECT id FROM raw_materials WHERE deleted_at IS NOT NULL)",
        [closing_id],
    )?;
    Ok(())
}

fn live_line_ids(conn: &Connection, closing_id: &str) -> AppResult<HashSet<String>> {
    let mut stmt = conn.prepare("SELECT id FROM raw_material_month_closing_lines WHERE closing_id=?1 AND deleted_at IS NULL")?;
    let ids = stmt.query_map([closing_id], |r| r.get(0))?.collect::<Result<_, _>>()?;
    Ok(ids)
}

/// Queue every line this transaction added, kept or retired. `before` holds the
/// ids that were live when it started.
fn record_lines(tx: &rusqlite::Transaction, closing_id: &str, before: &HashSet<String>) -> AppResult<()> {
    let mut stmt = tx.prepare("SELECT id, deleted_at IS NOT NULL FROM raw_material_month_closing_lines WHERE closing_id=?1 ORDER BY id")?;
    let lines: Vec<(String, bool)> = stmt.query_map([closing_id], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    for (id, deleted) in lines {
        let op = match (deleted, before.contains(&id)) {
            (true, true) => Operation::Delete,
            (true, false) => continue,
            (false, true) => Operation::Update,
            (false, false) => Operation::Insert,
        };
        record_change(tx, "raw_material_month_closing_lines", &id, op)?;
    }
    Ok(())
}

/// Save a full snapshot of manually entered remaining quantities. Changes are
/// atomic: an invalid line cannot partially overwrite an existing draft.
/// No purchase records are added or altered.
pub fn save_draft(
    conn: &mut Connection,
    month: &str,
    remaining: &[(String, f64)],
) -> AppResult<ClosingState> {
    period(month)?;
    with_transaction(conn, |tx| {
        check_sequence(tx, month)?;
        let existing = existing_closing(tx, month)?;
        if matches!(existing, Some((_, ref status)) if status == "closed") {
            return Err(AppError::Validation("closed month must be explicitly reopened before editing".into()));
        }
        if let Some((latest, _)) = latest_closing(tx)? {
            if latest.as_str() > month {
                return Err(AppError::Validation("cannot edit an earlier period while a later closing exists".into()));
            }
        }
        let balances = preview(tx, month)?;
        let entries: HashMap<&str, f64> = remaining.iter().map(|(id, q)| (id.as_str(), *q)).collect();
        if entries.len() != remaining.len() {
            return Err(AppError::Validation("duplicate raw material in closing".into()));
        }
        let known: HashSet<&str> = balances.iter().map(|b| b.raw_material_id.as_str()).collect();
        if entries.keys().any(|id| !known.contains(*id)) {
            return Err(AppError::Validation("unknown raw material in closing".into()));
        }
        let valued: Vec<ValuedClosing> = balances.iter().filter_map(|b| entries.get(b.raw_material_id.as_str())
            .map(|quantity| value_remaining(b, *quantity))).collect::<AppResult<_>>()?;
        let settings = settings_service::get_settings(tx)?;
        let header_op = if existing.is_some() { Operation::Update } else { Operation::Insert };
        let closing_id = if let Some((id, _)) = existing { id } else {
            let id = new_id();
            tx.execute(
                "INSERT INTO raw_material_month_closings(id,period_month,restaurant_id,device_id) VALUES(?1,?2,?3,?4)",
                params![id, month, settings.restaurant_id, settings.device_id],
            )?;
            id
        };
        let before = live_line_ids(tx, &closing_id)?;
        retire_lines_of_deleted_materials(tx, &closing_id)?;
        // Upsert, never delete: each (closing, material) line keeps its id for sync.
        for b in &balances {
            let v = valued.iter().find(|v| v.raw_material_id == b.raw_material_id);
            tx.execute(
                "INSERT INTO raw_material_month_closing_lines (id,closing_id,raw_material_id,opening_quantity,opening_value,purchased_quantity,purchased_value,remaining_quantity,closing_value,restaurant_id,device_id) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11) ON CONFLICT(closing_id,raw_material_id) DO UPDATE SET opening_quantity=excluded.opening_quantity,opening_value=excluded.opening_value,purchased_quantity=excluded.purchased_quantity,purchased_value=excluded.purchased_value,remaining_quantity=excluded.remaining_quantity,closing_value=excluded.closing_value,device_id=excluded.device_id,deleted_at=NULL",
                params![new_id(),closing_id,b.raw_material_id,b.opening_quantity,b.opening_value,b.purchased_quantity,b.purchased_value,v.map(|x|x.remaining_quantity),v.map(|x|x.closing_value),settings.restaurant_id,settings.device_id]
            )?;
        }
        tx.execute("UPDATE raw_material_month_closings SET updated_at=datetime('now') WHERE id=?1", [&closing_id])?;
        record_change(tx, "raw_material_month_closings", &closing_id, header_op)?;
        record_lines(tx, &closing_id, &before)?;
        Ok(ClosingState { month: month.into(), status: "draft".into(), lines: valued })
    })
}

/// Finalizing requires a completed material inventory and a finished month.
/// The stored closing values become the next month's opening balances through
/// preview(). They are never inserted as purchases.
pub fn close_month(conn: &mut Connection, month: &str) -> AppResult<ClosingState> {
    let (_, next) = period(month)?;
    let today_eat = chrono::Utc::now().with_timezone(&FixedOffset::east_opt(10800).unwrap()).date_naive();
    if next > today_eat {
        return Err(AppError::Validation("cannot finalize a month that has not ended".into()));
    }
    with_transaction(conn, |tx| {
        check_sequence(tx, month)?;
        let (id, status) = existing_closing(tx, month)?
            .ok_or_else(|| AppError::Validation("save a draft before closing".into()))?;
        if status != "draft" {
            return Err(AppError::Validation("month is already closed".into()));
        }
        if let Some((latest, _)) = latest_closing(tx)? {
            if latest != month {
                return Err(AppError::Validation("close the latest month first".into()));
            }
        }
        // Refresh the draft against actual purchases at the time of closing,
        // preventing a stale draft from silently misvaluing late entries.
        let before = live_line_ids(tx, &id)?;
        retire_lines_of_deleted_materials(tx, &id)?;
        let balances = preview(tx, month)?;
        let mut stmt = tx.prepare("SELECT raw_material_id,remaining_quantity FROM raw_material_month_closing_lines WHERE closing_id=?1 AND deleted_at IS NULL")?;
        let entries: Vec<(String, Option<f64>)> = stmt.query_map([&id], |r| Ok((r.get(0)?,r.get(1)?)))?
            .collect::<Result<_,_>>()?;
        drop(stmt);
        if entries.len() != balances.len() || entries.iter().any(|(_, qty)| qty.is_none()) {
            return Err(AppError::Validation("all material remaining quantities must be entered".into()));
        }
        let values: HashMap<String,f64> = entries.into_iter().map(|(id,q)| (id,q.unwrap())).collect();
        let mut computed = Vec::new();
        for b in balances {
            let qty = *values.get(b.raw_material_id.as_str()).ok_or_else(|| AppError::Validation("missing material".into()))?;
            let valued = value_remaining(&b, qty)?;
            tx.execute("UPDATE raw_material_month_closing_lines SET opening_quantity=?1,opening_value=?2,purchased_quantity=?3,purchased_value=?4,closing_value=?5 WHERE closing_id=?6 AND raw_material_id=?7",
                params![valued.opening_quantity,valued.opening_value,valued.purchased_quantity,valued.purchased_value,valued.closing_value,id,b.raw_material_id])?;
            computed.push(valued);
        }
        tx.execute("UPDATE raw_material_month_closings SET status='closed',closed_at=datetime('now'),updated_at=datetime('now') WHERE id=?1", [&id])?;
        record_lines(tx, &id, &before)?;
        record_change(tx, "raw_material_month_closings", &id, Operation::Update)?;
        Ok(ClosingState { month: month.into(), status: "closed".into(), lines: computed })
    })
}

/// Controlled correction: reopen only the latest closed period and require a
/// written reason. Historical records remain intact; subsequent months cannot
/// silently inherit changed values while locked.
pub fn reopen_month(conn: &mut Connection, month: &str, reason: &str) -> AppResult<()> {
    if reason.trim().len() < 5 {
        return Err(AppError::Validation("a correction reason of at least five characters is required".into()));
    }
    with_transaction(conn, |tx| {
        let (id, status) = existing_closing(tx, month)?
            .ok_or_else(|| AppError::Validation("closing does not exist".into()))?;
        if status != "closed" {
            return Err(AppError::Validation("month is not closed".into()));
        }
        if latest_closing(tx)?.map(|(m,_)| m) != Some(month.to_string()) {
            return Err(AppError::Validation("reopen later months first to preserve carry-forward".into()));
        }
        let settings = settings_service::get_settings(tx)?;
        let audit_id = new_id();
        tx.execute("INSERT INTO raw_material_closing_audit(id,closing_id,action,reason,restaurant_id,device_id) VALUES(?1,?2,'reopen',?3,?4,?5)",
            params![audit_id,id,reason.trim(),settings.restaurant_id,settings.device_id])?;
        tx.execute("UPDATE raw_material_month_closings SET status='draft',closed_at=NULL,updated_at=datetime('now') WHERE id=?1",[&id])?;
        record_change(tx, "raw_material_month_closings", &id, Operation::Update)?;
        record_change(tx, "raw_material_closing_audit", &audit_id, Operation::Insert)?;
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::migrations;
    use crate::services::raw_material_service;

    fn db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys=ON").unwrap();
        migrations::run(&conn).unwrap();
        conn
    }

    #[test]
    fn weighted_average_and_consumption() {
        let c = db();
        let meat = raw_material_service::create_raw_material(&c,"Meat","kg").unwrap();
        c.execute("INSERT INTO raw_material_purchases(raw_material_id,quantity,unit_cost,total_cost,purchase_date) VALUES (?1,10,200,2000,'2026-10-05 00:00:00')", [&meat.id]).unwrap();
        c.execute("INSERT INTO raw_material_purchases(raw_material_id,quantity,unit_cost,total_cost,purchase_date) VALUES (?1,10,400,4000,'2026-10-10 00:00:00')", [&meat.id]).unwrap();
        let b = preview(&c,"2026-10-01").unwrap().remove(0);
        assert_eq!(b.purchased_quantity,20.0);
        assert_eq!(b.weighted_unit_cost,300.0);
        assert_eq!(b.available_value,6000);
        let result = value_remaining(&b,5.0).unwrap();
        assert_eq!(result.closing_value,1500);
        assert_eq!(result.consumed_value,4500);
        assert!(value_remaining(&b,21.0).is_err());
    }

    #[test]
    fn following_month_carries_value_without_new_purchase() {
        let c = db();
        let m = raw_material_service::create_raw_material(&c,"Meat","kg").unwrap();
        c.execute("INSERT INTO raw_material_month_closings(period_month,status,closed_at) VALUES('2026-10-01','closed',datetime('now'))", []).unwrap();
        let id: String = c.query_row("SELECT id FROM raw_material_month_closings", [], |r| r.get(0)).unwrap();
        c.execute("INSERT INTO raw_material_month_closing_lines(closing_id,raw_material_id,purchased_quantity,purchased_value,remaining_quantity,closing_value) VALUES(?1,?2,20,6000,5,1500)", params![id,m.id]).unwrap();
        c.execute("INSERT INTO raw_material_purchases(raw_material_id,quantity,unit_cost,total_cost,purchase_date) VALUES (?1,5,500,2500,'2026-11-05 00:00:00')", [&m.id]).unwrap();
        let b = preview(&c,"2026-11-01").unwrap().remove(0);
        assert_eq!(b.opening_quantity,5.0);
        assert_eq!(b.opening_value,1500);
        assert_eq!(b.purchased_quantity,5.0);
        assert_eq!(b.purchased_value,2500);
        assert_eq!(b.weighted_unit_cost,400.0);
        assert_eq!(value_remaining(&b,4.0).unwrap().consumed_value,2400);
    }

    #[test]
    fn save_close_carry_forward_and_reopen() {
        let mut c = db();
        let meat = raw_material_service::create_raw_material(&c,"Meat","kg").unwrap();
        c.execute("INSERT INTO raw_material_purchases(raw_material_id,quantity,unit_cost,total_cost,purchase_date) VALUES(?1,20,300,6000,'2025-10-05 00:00:00')",[&meat.id]).unwrap();
        let draft = save_draft(&mut c,"2025-10-01",&[(meat.id.clone(),5.0)]).unwrap();
        assert_eq!(draft.status,"draft");
        assert_eq!(draft.lines[0].closing_value,1500);
        let done = close_month(&mut c,"2025-10-01").unwrap();
        assert_eq!(done.lines[0].consumed_value,4500);
        assert!(close_month(&mut c,"2025-10-01").is_err());
        assert!(save_draft(&mut c,"2025-10-01",&[(meat.id.clone(),4.0)]).is_err());
        let november = preview(&c,"2025-11-01").unwrap();
        assert_eq!(november[0].opening_value,1500);
        assert_eq!(november[0].opening_quantity,5.0);
        assert!(reopen_month(&mut c,"2025-10-01","").is_err());
        reopen_month(&mut c,"2025-10-01","Correct count").unwrap();
        assert!(preview(&c,"2025-11-01").is_err());
        assert_eq!(save_draft(&mut c,"2025-10-01",&[(meat.id.clone(),4.0)]).unwrap().lines[0].closing_value,1200);
        assert_eq!(close_month(&mut c,"2025-10-01").unwrap().lines[0].consumed_value,4800);
        let count:i64=c.query_row("SELECT COUNT(*) FROM raw_material_closing_audit",[],|r|r.get(0)).unwrap();
        assert_eq!(count,1);
    }

    #[test]
    fn invalid_drafts_roll_back_and_gaps_are_rejected() {
        let mut c = db();
        let meat = raw_material_service::create_raw_material(&c,"Meat","kg").unwrap();
        c.execute("INSERT INTO raw_material_purchases(raw_material_id,quantity,unit_cost,total_cost,purchase_date) VALUES(?1,10,50,500,'2025-10-05 00:00:00')",[&meat.id]).unwrap();
        assert!(save_draft(&mut c,"2025-10-01",&[(meat.id.clone(),11.0)]).is_err());
        let count:i64=c.query_row("SELECT COUNT(*) FROM raw_material_month_closings",[],|r|r.get(0)).unwrap();
        assert_eq!(count,0);
        save_draft(&mut c,"2025-10-01",&[(meat.id.clone(),3.0)]).unwrap();
        assert!(save_draft(&mut c,"2025-12-01",&[(meat.id.clone(),0.0)]).is_err());
        assert!(save_draft(&mut c,"2025-09-01",&[(meat.id.clone(),0.0)]).is_err());
        close_month(&mut c,"2025-10-01").unwrap();
        save_draft(&mut c,"2025-11-01",&[(meat.id.clone(),3.0)]).unwrap();
        close_month(&mut c,"2025-11-01").unwrap();
        assert!(reopen_month(&mut c,"2025-10-01","Correction request").is_err());
    }

    #[test]
    fn uneven_split_rounds_once_and_closing_plus_consumed_equals_available() {
        let c = db();
        let m = raw_material_service::create_raw_material(&c,"Flour","kg").unwrap();
        // 7 kg bought for exactly 10.00 (1000): 3 kg left is 428.57 -> 429
        c.execute("INSERT INTO raw_material_purchases(raw_material_id,quantity,unit_cost,total_cost,purchase_date) VALUES(?1,7,143,1000,'2026-10-05 00:00:00')",[&m.id]).unwrap();
        let b = preview(&c,"2026-10-01").unwrap().remove(0);
        let v = value_remaining(&b,3.0).unwrap();
        assert_eq!((v.closing_value, v.consumed_value), (429, 571));
        assert_eq!(v.closing_value + v.consumed_value, b.available_value);
        // counting everything keeps the exact value, counting nothing consumes everything
        assert_eq!(value_remaining(&b,7.0).unwrap().closing_value, 1000);
        let none = value_remaining(&b,0.0).unwrap();
        assert_eq!((none.closing_value, none.consumed_value), (0, 1000));
    }

    #[test]
    fn closing_values_are_stored_as_integers_and_carry_forward_exactly() {
        let mut c = db();
        let m = raw_material_service::create_raw_material(&c,"Rice","kg").unwrap();
        c.execute("INSERT INTO raw_material_purchases(raw_material_id,quantity,unit_cost,total_cost,purchase_date) VALUES(?1,3,334,1001,'2025-10-05 00:00:00')",[&m.id]).unwrap();
        save_draft(&mut c,"2025-10-01",&[(m.id.clone(),1.0)]).unwrap(); // 1001/3 = 333.67 -> 334
        let kinds: String = c.query_row("SELECT typeof(opening_value)||typeof(purchased_value)||typeof(closing_value) FROM raw_material_month_closing_lines",[],|r|r.get(0)).unwrap();
        assert_eq!(kinds,"integerintegerinteger");
        let done = close_month(&mut c,"2025-10-01").unwrap();
        assert_eq!((done.lines[0].closing_value, done.lines[0].consumed_value), (334, 667));
        let nov = preview(&c,"2025-11-01").unwrap().remove(0);
        assert_eq!((nov.opening_quantity, nov.opening_value, nov.purchased_value, nov.available_value), (1.0, 334, 0, 334));
        // nothing bought in November: leaving it all unused keeps exactly 334
        assert_eq!(value_remaining(&nov,1.0).unwrap().closing_value, 334);
    }

    #[test]
    fn east_africa_month_boundary() {
        let c = db();
        let m = raw_material_service::create_raw_material(&c,"Oil","L").unwrap();
        c.execute("INSERT INTO raw_material_purchases(raw_material_id,quantity,unit_cost,total_cost,purchase_date) VALUES(?1,1,10,10,'2026-09-30 21:30:00')",[&m.id]).unwrap();
        let b = preview(&c,"2026-10-01").unwrap().remove(0);
        assert_eq!(b.purchased_quantity,1.0);
    }

    #[test]
    fn closing_lines_and_audit_use_uuid_ids_and_unknown_materials_are_rejected() {
        let mut c = db();
        let meat = raw_material_service::create_raw_material(&c,"Meat","kg").unwrap();
        c.execute("INSERT INTO raw_material_purchases(raw_material_id,quantity,unit_cost,total_cost,purchase_date) VALUES(?1,10,50,500,'2025-10-05 00:00:00')",[&meat.id]).unwrap();
        let state = save_draft(&mut c,"2025-10-01",&[(meat.id.clone(),3.0)]).unwrap();
        assert_eq!(state.lines[0].raw_material_id, meat.id);
        let ids: (i64, i64, i64) = c.query_row(
            "SELECT (SELECT COUNT(*) FROM raw_material_month_closings WHERE length(id)=36),
                    (SELECT COUNT(*) FROM raw_material_month_closing_lines WHERE length(id)=36 AND closing_id IN (SELECT id FROM raw_material_month_closings) AND raw_material_id=?1),
                    (SELECT COUNT(*) FROM raw_material_month_closing_lines)", [&meat.id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap();
        assert_eq!(ids, (1, 1, 1));
        // saving again replaces the lines instead of duplicating them
        save_draft(&mut c,"2025-10-01",&[(meat.id.clone(),4.0)]).unwrap();
        let lines: i64 = c.query_row("SELECT COUNT(*) FROM raw_material_month_closing_lines", [], |r| r.get(0)).unwrap();
        assert_eq!(lines, 1);
        assert!(save_draft(&mut c,"2025-10-01",&[("not-a-material".to_string(),1.0)]).is_err());
        close_month(&mut c,"2025-10-01").unwrap();
        reopen_month(&mut c,"2025-10-01","Correct count").unwrap();
        let audit: i64 = c.query_row("SELECT COUNT(*) FROM raw_material_closing_audit WHERE length(id)=36 AND closing_id IN (SELECT id FROM raw_material_month_closings)", [], |r| r.get(0)).unwrap();
        assert_eq!(audit, 1);
    }

    #[test]
    fn saving_a_draft_again_updates_lines_in_place() {
        let mut c = db();
        let meat = raw_material_service::create_raw_material(&c,"Meat","kg").unwrap();
        c.execute("INSERT INTO raw_material_purchases(raw_material_id,quantity,unit_cost,total_cost,purchase_date) VALUES(?1,10,50,500,'2025-10-05 00:00:00')",[&meat.id]).unwrap();
        let line = |c: &Connection| -> (String, i64, i64) {
            c.query_row("SELECT id, closing_value, (SELECT COUNT(*) FROM raw_material_month_closing_lines) FROM raw_material_month_closing_lines WHERE deleted_at IS NULL",
                [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap()
        };
        save_draft(&mut c,"2025-10-01",&[(meat.id.clone(),3.0)]).unwrap();
        let first = line(&c);
        save_draft(&mut c,"2025-10-01",&[(meat.id.clone(),4.0)]).unwrap();
        let second = line(&c);
        assert_eq!((first.1, first.2), (150, 1));
        assert_eq!((second.0, second.1, second.2), (first.0, 200, 1));
    }

    #[test]
    fn a_deleted_material_leaves_the_draft_and_does_not_block_closing() {
        let mut c = db();
        let meat = raw_material_service::create_raw_material(&c,"Meat","kg").unwrap();
        let oil = raw_material_service::create_raw_material(&c,"Oil","l").unwrap();
        save_draft(&mut c,"2025-10-01",&[(meat.id.clone(),0.0),(oil.id.clone(),0.0)]).unwrap();
        c.execute("UPDATE raw_materials SET deleted_at=datetime('now') WHERE id=?1",[&oil.id]).unwrap();
        assert_eq!(preview(&c,"2025-10-01").unwrap().len(),1);
        assert_eq!(close_month(&mut c,"2025-10-01").unwrap().lines.len(),1);
    }

    #[test]
    fn material_purchase_and_closing_writes_are_queued_in_push_order() {
        let mut c = db();
        let take = |c: &Connection| -> Vec<String> {
            let rows = crate::sync::queue::pending(c, 100).unwrap();
            c.execute("DELETE FROM sync_queue", []).unwrap();
            rows.into_iter().map(|e| format!("{} {:?}", e.table_name.replace("raw_material_", ""), e.operation)).collect()
        };
        let meat = raw_material_service::create_raw_material(&c,"Meat","kg").unwrap();
        raw_material_service::record_purchase(&c,&meat.id,2.0,100,None,None).unwrap();
        assert_eq!(take(&c), ["raw_materials Insert", "purchases Insert"]);
        // Move the purchase into the month being closed.
        c.execute("UPDATE raw_material_purchases SET purchase_date='2025-10-05 00:00:00'",[]).unwrap();

        save_draft(&mut c,"2025-10-01",&[(meat.id.clone(),1.0)]).unwrap();
        assert_eq!(take(&c), ["month_closings Insert", "month_closing_lines Insert"]);
        close_month(&mut c,"2025-10-01").unwrap();
        assert_eq!(take(&c), ["month_closing_lines Update", "month_closings Update"]);
        reopen_month(&mut c,"2025-10-01","Correct count").unwrap();
        assert_eq!(take(&c), ["month_closings Update", "closing_audit Insert"]);
        assert!(save_draft(&mut c,"2025-10-01",&[(meat.id.clone(),9.0)]).is_err());
        assert!(take(&c).is_empty());
    }
}
