//! POS checkout — the core of the system.
//!
//! Given a waiter, an optional cashier, a payment method, and a cart of
//! (item_id, quantity) lines, `checkout` looks up each item, computes
//! quantities/line totals/line costs per the ready-made vs. cookable
//! rule, and atomically writes the sale header + line items. Nothing is
//! half-written: if any line references a missing/inactive item, the
//! whole sale is rejected and nothing is saved.

use chrono::{NaiveDateTime, Utc};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use crate::database::schema::payment_method as pm;
use crate::database::transactions::with_transaction;
use crate::errors::{AppError, AppResult};
use crate::ids::new_id;
use crate::models::item::ItemType;
use crate::models::{PaymentMethod, Sale, SaleItem};
use crate::money::Minor;
use crate::services::settings_service;
use crate::sync::{queue::Operation, record_change};

/// A sale can only be reversed within this many hours of being made.
pub const REVERSAL_WINDOW_HOURS: i64 = 24;

/// Base `SELECT` for sale rows (`Sale::from_row` reads every column of
/// `sales`). Callers append their own `WHERE`; soft-deleted sales are NOT
/// filtered here.
pub(crate) const SALE_SELECT: &str = "SELECT sales.* FROM sales";

#[derive(Debug, Clone, Deserialize)]
pub struct CartLine {
    /// The item's UUID.
    pub item_id: String,
    pub quantity: i64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CheckoutRequest {
    /// The waiter's UUID.
    pub waiter_id: String,
    /// Who rang the sale up. NEVER read from the frontend: it is skipped when
    /// deserializing (always `None` from JSON) and `commands::pos::checkout`
    /// fills it in from the backend session (P1-88).
    #[serde(skip_deserializing)]
    pub user_id: Option<String>,
    pub payment_method: PaymentMethod,
    pub lines: Vec<CartLine>,
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CheckoutResult {
    pub sale: Sale,
    pub items: Vec<SaleItem>,
}

/// Internal row shape fetched for each cart line before totals are computed.
struct PricedItem {
    id: String,
    name: String,
    item_type: ItemType,
    /// Minor units (integer money, see `crate::money`).
    unit_price: Minor,
    unit_cost: Option<Minor>,
    is_active: bool,
}

/// `unit * quantity` in minor units; an absurd cart that would overflow is
/// rejected instead of wrapping around.
fn line_amount(unit: Minor, quantity: i64) -> AppResult<Minor> {
    unit.checked_mul(quantity)
        .ok_or_else(|| AppError::Validation("the amount for this sale is too large".into()))
}

/// Adds minor-unit amounts, rejecting overflow.
fn sum_amounts(amounts: impl IntoIterator<Item = Minor>) -> AppResult<Minor> {
    amounts.into_iter().try_fold(0, |acc: Minor, x| acc.checked_add(x))
        .ok_or_else(|| AppError::Validation("the amount for this sale is too large".into()))
}

pub fn checkout(conn: &mut Connection, req: CheckoutRequest) -> AppResult<CheckoutResult> {
    if req.lines.is_empty() {
        return Err(AppError::Validation("a sale must have at least one item".into()));
    }
    for line in &req.lines {
        if line.quantity <= 0 {
            return Err(AppError::Validation(format!(
                "quantity for item {} must be greater than zero",
                line.item_id
            )));
        }
    }

    with_transaction(conn, |tx| {
        // Resolve and price every cart line up front. Any missing or
        // inactive item aborts the whole sale before anything is written.
        let mut priced: Vec<(PricedItem, i64)> = Vec::with_capacity(req.lines.len());
        for line in &req.lines {
            let item = tx
                .query_row(
                    "SELECT id, name, type, selling_price, purchase_cost, is_active FROM items WHERE id = ?1 AND deleted_at IS NULL",
                    [&line.item_id],
                    |row| {
                        Ok(PricedItem {
                            id: row.get(0)?,
                            name: row.get(1)?,
                            item_type: row.get(2)?,
                            unit_price: row.get(3)?,
                            unit_cost: row.get(4)?,
                            is_active: row.get(5)?,
                        })
                    },
                )
                .map_err(|_| AppError::NotFound(format!("item {}", line.item_id)))?;

            if !item.is_active {
                return Err(AppError::Validation(format!("item '{}' is not active", item.name)));
            }

            priced.push((item, line.quantity));
        }

        // Compute totals. Cookable items contribute 0 to cost here —
        // their true cost is tracked independently via raw materials.
        let total_quantity: i64 = priced.iter().map(|(_, q)| q).sum();
        // All money below is whole minor units: no floats, so a total is
        // always exactly the sum of its lines.
        let mut line_amounts: Vec<(Minor, Minor)> = Vec::with_capacity(priced.len());
        for (item, q) in &priced {
            line_amounts.push((
                line_amount(item.unit_price, *q)?,
                line_amount(item.unit_cost.unwrap_or(0), *q)?,
            ));
        }
        let total_amount = sum_amounts(line_amounts.iter().map(|(t, _)| *t))?;
        let total_cost = sum_amounts(line_amounts.iter().map(|(_, c)| *c))?;
        let total_profit = total_amount - total_cost;

        // The waiter must exist and not be soft-deleted.
        tx.query_row(
            "SELECT id FROM waiters WHERE id = ?1 AND deleted_at IS NULL",
            [&req.waiter_id],
            |row| row.get::<_, String>(0),
        )
        .map_err(|_| AppError::NotFound(format!("waiter {}", req.waiter_id)))?;

        let settings = settings_service::get_settings(tx)?;
        let sale_id = new_id();

        let payment_method_str = req.payment_method.as_str();
        debug_assert!([pm::CASH, pm::CARD, pm::OTHER].contains(&payment_method_str));

        tx.execute(
            "INSERT INTO sales (id, waiter_id, user_id, total_quantity, total_amount, total_cost, total_profit, payment_method, note, restaurant_id, device_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            rusqlite::params![
                sale_id,
                req.waiter_id,
                req.user_id,
                total_quantity,
                total_amount,
                total_cost,
                total_profit,
                req.payment_method,
                req.note,
                settings.restaurant_id,
                settings.device_id,
            ],
        )?;

        // Outbox order: the sale first, then its lines.
        record_change(tx, "sales", &sale_id, Operation::Insert)?;

        let mut items = Vec::with_capacity(priced.len());
        for ((item, quantity), (line_total, line_cost)) in priced.iter().zip(&line_amounts) {

            let sale_item_id = new_id();
            tx.execute(
                "INSERT INTO sale_items (id, sale_id, item_id, item_name, item_type, quantity, unit_price, unit_cost, line_total, line_cost, restaurant_id, device_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                rusqlite::params![
                    sale_item_id,
                    sale_id,
                    item.id,
                    item.name,
                    item.item_type,
                    quantity,
                    item.unit_price,
                    item.unit_cost,
                    line_total,
                    line_cost,
                    settings.restaurant_id,
                    settings.device_id,
                ],
            )?;
            record_change(tx, "sale_items", &sale_item_id, Operation::Insert)?;
            items.push(tx.query_row(
                "SELECT * FROM sale_items WHERE id = ?1",
                [sale_item_id],
                SaleItem::from_row,
            )?);
        }

        let sale = tx.query_row(&format!("{SALE_SELECT} WHERE sales.id = ?1"), [&sale_id], Sale::from_row)?;

        Ok(CheckoutResult { sale, items })
    })
}

/// List sales, optionally narrowed to a waiter and/or a `created_at` window.
/// `from`/`to` are inclusive and expected in the same
/// `"YYYY-MM-DD HH:MM:SS"` shape the rest of the app uses for date-range
/// queries (see `dates.js::monthRange` on the frontend) so a caller can
/// pass a single day (`from == to`'s date at 00:00:00/23:59:59) or a wider
/// range interchangeably. `limit` is optional — omit it to get every sale
/// in the window, which a date-bounded query already keeps to a sane size.
pub fn list_sales(
    conn: &Connection,
    waiter_id: Option<&str>,
    from: Option<&str>,
    to: Option<&str>,
    limit: Option<i64>,
) -> AppResult<Vec<Sale>> {
    let mut sql = format!("{SALE_SELECT} WHERE sales.deleted_at IS NULL");
    let mut params: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();

    if let Some(id) = waiter_id {
        sql.push_str(" AND sales.waiter_id = ?");
        params.push(Box::new(id.to_string()));
    }
    if let Some(f) = from {
        sql.push_str(" AND sales.created_at >= ?");
        params.push(Box::new(f.to_string()));
    }
    if let Some(t) = to {
        sql.push_str(" AND sales.created_at <= ?");
        params.push(Box::new(t.to_string()));
    }
    sql.push_str(" ORDER BY sales.created_at DESC");
    if let Some(lim) = limit {
        sql.push_str(" LIMIT ?");
        params.push(Box::new(lim));
    }

    let mut stmt = conn.prepare(&sql)?;
    let param_refs: Vec<&dyn rusqlite::ToSql> = params.iter().map(|p| p.as_ref()).collect();
    let rows = stmt.query_map(param_refs.as_slice(), Sale::from_row)?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

/// Reverse (void) a sale, but only within `REVERSAL_WINDOW_HOURS` of when
/// it was made. The row is kept — not deleted — with `is_reversed` set, so
/// it still appears in sales history for audit purposes, but every
/// revenue/cost/profit calculation and waiter-receivable total excludes it
/// (see the `is_reversed = 0` filters in financial_service, waiter_service,
/// and report_service).
pub fn reverse_sale(conn: &Connection, sale_id: &str) -> AppResult<Sale> {
    let sale = conn
        .query_row(&format!("{SALE_SELECT} WHERE sales.id = ?1 AND sales.deleted_at IS NULL"), [sale_id], Sale::from_row)
        .map_err(|_| AppError::NotFound(format!("sale {sale_id}")))?;

    if sale.is_reversed {
        return Err(AppError::Validation("this sale has already been reversed".into()));
    }

    // created_at is stored in UTC (SQLite's datetime('now')); compare
    // against UTC "now" to match, same reasoning as the dashboard/report
    // date-boundary fix.
    let created_at = NaiveDateTime::parse_from_str(&sale.created_at, "%Y-%m-%d %H:%M:%S")
        .map_err(|_| AppError::Internal("could not parse sale timestamp".into()))?;
    let age_hours = (Utc::now().naive_utc() - created_at).num_hours();
    if age_hours >= REVERSAL_WINDOW_HOURS {
        return Err(AppError::Validation(format!(
            "sales can only be reversed within {REVERSAL_WINDOW_HOURS} hours of the sale"
        )));
    }

    let settings = settings_service::get_settings(conn)?;
    let tx = conn.unchecked_transaction()?;
    tx.execute(
        "UPDATE sales SET is_reversed = 1, reversed_at = datetime('now'), device_id = COALESCE(?2, device_id), restaurant_id = COALESCE(?3, restaurant_id) WHERE id = ?1",
        rusqlite::params![sale_id, settings.device_id, settings.restaurant_id],
    )?;

    record_change(&tx, "sales", sale_id, Operation::Update)?;
    let reversed = tx.query_row(&format!("{SALE_SELECT} WHERE sales.id = ?1"), [sale_id], Sale::from_row)?;
    tx.commit()?;
    Ok(reversed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::migrations;
    use crate::services::{inventory_service, waiter_service};
    use crate::services::inventory_service::NewItem;

    fn db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        migrations::run(&conn).unwrap();
        conn
    }

    #[test]
    fn mixed_cart_computes_correct_totals() {
        let mut conn = db();
        let waiter = waiter_service::create_waiter(&conn, "Alex", None, None).unwrap();
        let cola = inventory_service::create_item(&conn, NewItem {
            category_id: None, name: "Cola".into(), item_type: ItemType::ReadyMade,
            purchase_cost: Some(50), selling_price: 200,
        }).unwrap();
        let chicken = inventory_service::create_item(&conn, NewItem {
            category_id: None, name: "Grilled Chicken".into(), item_type: ItemType::Cookable,
            purchase_cost: None, selling_price: 800,
        }).unwrap();

        let result = checkout(&mut conn, CheckoutRequest {
            waiter_id: waiter.id.clone(),
            user_id: None,
            payment_method: PaymentMethod::Cash,
            lines: vec![
                CartLine { item_id: cola.id.clone(), quantity: 3 },
                CartLine { item_id: chicken.id.clone(), quantity: 2 },
            ],
            note: None,
        }).unwrap();

        assert_eq!(result.sale.total_quantity, 5);
        // minor units: 3 x 2.00 + 2 x 8.00 = 22.00
        assert_eq!(result.sale.total_amount, 2200);
        assert_eq!(result.sale.total_cost, 150); // only cola contributes cost (3 x 0.50)
        assert_eq!(result.sale.total_profit, 2050);
        assert_eq!(result.items.len(), 2);

        // Waiter receivable should reflect the new unsettled sale.
        // waiter_service still returns f64 until its own money task; the value is in minor units
        assert_eq!(waiter_service::get_receivable(&conn, &waiter.id).unwrap(), 2200.0);
    }

    #[test]
    fn empty_cart_is_rejected() {
        let mut conn = db();
        let waiter = waiter_service::create_waiter(&conn, "Alex", None, None).unwrap();
        let result = checkout(&mut conn, CheckoutRequest {
            waiter_id: waiter.id.clone(), user_id: None, payment_method: PaymentMethod::Cash,
            lines: vec![], note: None,
        });
        assert!(result.is_err());
    }

    #[test]
    fn nonexistent_item_aborts_the_whole_sale() {
        let mut conn = db();
        let waiter = waiter_service::create_waiter(&conn, "Alex", None, None).unwrap();
        let cola = inventory_service::create_item(&conn, NewItem {
            category_id: None, name: "Cola".into(), item_type: ItemType::ReadyMade,
            purchase_cost: Some(50), selling_price: 200,
        }).unwrap();

        let result = checkout(&mut conn, CheckoutRequest {
            waiter_id: waiter.id.clone(), user_id: None, payment_method: PaymentMethod::Cash,
            lines: vec![
                CartLine { item_id: cola.id.clone(), quantity: 1 },
                CartLine { item_id: "missing-item".into(), quantity: 1 }, // doesn't exist
            ],
            note: None,
        });
        assert!(result.is_err());

        // Nothing should have been written — not even the valid cola line.
        let count: i64 = conn.query_row("SELECT COUNT(*) FROM sales", [], |r| r.get(0)).unwrap();
        assert_eq!(count, 0, "a failed checkout must not leave a partial sale");
    }

    #[test]
    fn inactive_item_is_rejected() {
        let mut conn = db();
        let waiter = waiter_service::create_waiter(&conn, "Alex", None, None).unwrap();
        let cola = inventory_service::create_item(&conn, NewItem {
            category_id: None, name: "Cola".into(), item_type: ItemType::ReadyMade,
            purchase_cost: Some(50), selling_price: 200,
        }).unwrap();
        inventory_service::set_item_active(&conn, &cola.id, false).unwrap();

        let result = checkout(&mut conn, CheckoutRequest {
            waiter_id: waiter.id.clone(), user_id: None, payment_method: PaymentMethod::Cash,
            lines: vec![CartLine { item_id: cola.id.clone(), quantity: 1 }],
            note: None,
        });
        assert!(result.is_err());
    }

    #[test]
    fn reversing_a_recent_sale_marks_it_reversed_and_drops_the_receivable() {
        let mut conn = db();
        let waiter = waiter_service::create_waiter(&conn, "Alex", None, None).unwrap();
        let cola = inventory_service::create_item(&conn, NewItem {
            category_id: None, name: "Cola".into(), item_type: ItemType::ReadyMade,
            purchase_cost: Some(50), selling_price: 200,
        }).unwrap();
        let result = checkout(&mut conn, CheckoutRequest {
            waiter_id: waiter.id.clone(), user_id: None, payment_method: PaymentMethod::Cash,
            lines: vec![CartLine { item_id: cola.id.clone(), quantity: 4 }],
            note: None,
        }).unwrap();
        assert_eq!(waiter_service::get_receivable(&conn, &waiter.id).unwrap(), 800.0);

        let reversed = reverse_sale(&conn, &result.sale.id).unwrap();
        assert!(reversed.is_reversed);
        assert!(reversed.reversed_at.is_some());
        assert_eq!(waiter_service::get_receivable(&conn, &waiter.id).unwrap(), 0.0);
    }

    #[test]
    fn reversing_an_already_reversed_sale_is_rejected() {
        let mut conn = db();
        let waiter = waiter_service::create_waiter(&conn, "Alex", None, None).unwrap();
        let cola = inventory_service::create_item(&conn, NewItem {
            category_id: None, name: "Cola".into(), item_type: ItemType::ReadyMade,
            purchase_cost: Some(50), selling_price: 200,
        }).unwrap();
        let result = checkout(&mut conn, CheckoutRequest {
            waiter_id: waiter.id.clone(), user_id: None, payment_method: PaymentMethod::Cash,
            lines: vec![CartLine { item_id: cola.id.clone(), quantity: 1 }],
            note: None,
        }).unwrap();
        reverse_sale(&conn, &result.sale.id).unwrap();
        assert!(reverse_sale(&conn, &result.sale.id).is_err());
    }

    #[test]
    fn reversing_a_sale_older_than_the_window_is_rejected() {
        let conn = db();
        let waiter = waiter_service::create_waiter(&conn, "Alex", None, None).unwrap();
        let cola = inventory_service::create_item(&conn, NewItem {
            category_id: None, name: "Cola".into(), item_type: ItemType::ReadyMade,
            purchase_cost: Some(50), selling_price: 200,
        }).unwrap();
        let sale_id = new_id();
        conn.execute(
            "INSERT INTO sales (id, waiter_id, total_quantity, total_amount, total_cost, total_profit, payment_method, created_at)
             VALUES (?1, ?2, 1, 200, 50, 150, 'cash', datetime('now', '-25 hours'))",
            rusqlite::params![sale_id, waiter.id],
        ).unwrap();
        let _ = cola; // item not needed further; kept for readability of the setup
        assert!(reverse_sale(&conn, &sale_id).is_err());
    }

    #[test]
    fn reversing_a_nonexistent_sale_is_rejected() {
        let conn = db();
        assert!(matches!(reverse_sale(&conn, "missing-sale"), Err(AppError::NotFound(_))));
    }

    // ---- UUID ids (P1-43) ----

    fn one_line_request(conn: &Connection, waiter_id: String) -> CheckoutRequest {
        let cola = inventory_service::create_item(conn, NewItem {
            category_id: None, name: format!("Cola {waiter_id}"), item_type: ItemType::ReadyMade,
            purchase_cost: Some(50), selling_price: 200,
        }).unwrap();
        CheckoutRequest {
            waiter_id, user_id: None, payment_method: PaymentMethod::Cash,
            lines: vec![CartLine { item_id: cola.id.clone(), quantity: 1 }], note: None,
        }
    }

    #[test]
    fn checkout_stores_the_waiter_uuid_on_the_sale() {
        let mut conn = db();
        let waiter = waiter_service::create_waiter(&conn, "Alex", None, None).unwrap();
        let req = one_line_request(&conn, waiter.id.clone());
        let result = checkout(&mut conn, req).unwrap();
        assert_eq!(result.sale.waiter_id, waiter.id);
    }

    #[test]
    fn checkout_with_an_unknown_or_deleted_waiter_is_not_found_and_writes_nothing() {
        let mut conn = db();
        let waiter = waiter_service::create_waiter(&conn, "Alex", None, None).unwrap();
        let req = one_line_request(&conn, "no-such-waiter".into());
        assert!(matches!(checkout(&mut conn, req), Err(AppError::NotFound(_))));
        conn.execute("UPDATE waiters SET deleted_at = datetime('now') WHERE id = ?1", [&waiter.id]).unwrap();
        let req = one_line_request(&conn, waiter.id.clone());
        assert!(matches!(checkout(&mut conn, req), Err(AppError::NotFound(_))));
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM sales", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 0);
    }

    #[test]
    fn list_sales_filters_by_waiter_uuid() {
        let mut conn = db();
        let a = waiter_service::create_waiter(&conn, "Ann", None, None).unwrap();
        let b = waiter_service::create_waiter(&conn, "Bob", None, None).unwrap();
        let req = one_line_request(&conn, a.id.clone());
        checkout(&mut conn, req).unwrap();
        let req = one_line_request(&conn, b.id.clone());
        checkout(&mut conn, req).unwrap();
        let req = one_line_request(&conn, b.id.clone());
        checkout(&mut conn, req).unwrap();

        assert_eq!(list_sales(&conn, None, None, None, None).unwrap().len(), 3);
        let only_b = list_sales(&conn, Some(&b.id), None, None, None).unwrap();
        assert_eq!(only_b.len(), 2);
        assert!(only_b.iter().all(|s| s.waiter_id == b.id));
        assert!(list_sales(&conn, Some("no-such-waiter"), None, None, None).unwrap().is_empty());
        let receivable = waiter_service::list_receivable_sales(&conn, &b.id).unwrap();
        assert_eq!(receivable.len(), 2);
        assert_eq!(receivable[0].waiter_id, b.id);
    }

    #[test]
    fn sale_and_lines_get_uuid_v7_ids_and_sync_columns() {
        let mut conn = db();
        let waiter = waiter_service::create_waiter(&conn, "Alex", None, None).unwrap();
        let settings = settings_service::get_settings(&conn).unwrap();
        let cola = inventory_service::create_item(&conn, NewItem {
            category_id: None, name: "Cola".into(), item_type: ItemType::ReadyMade,
            purchase_cost: Some(50), selling_price: 200,
        }).unwrap();
        let steak = inventory_service::create_item(&conn, NewItem {
            category_id: None, name: "Steak".into(), item_type: ItemType::Cookable,
            purchase_cost: None, selling_price: 900,
        }).unwrap();
        let result = checkout(&mut conn, CheckoutRequest {
            waiter_id: waiter.id.clone(), user_id: None, payment_method: PaymentMethod::Card,
            lines: vec![CartLine { item_id: cola.id.clone(), quantity: 2 }, CartLine { item_id: steak.id.clone(), quantity: 1 }],
            note: Some("table 4".into()),
        }).unwrap();

        assert_eq!(result.sale.id.len(), 36);
        assert_eq!(result.sale.restaurant_id, settings.restaurant_id);
        assert_eq!(result.sale.device_id, settings.device_id);
        assert!(result.sale.deleted_at.is_none());
        assert_eq!(result.items.len(), 2);
        for line in &result.items {
            assert_eq!(line.id.len(), 36);
            assert_eq!(line.sale_id, result.sale.id);
            assert_eq!(line.restaurant_id, settings.restaurant_id);
            assert_eq!(line.device_id, settings.device_id);
        }
        assert_ne!(result.items[0].id, result.items[1].id);
        assert_eq!(result.items[0].item_id, cola.id);
        assert_eq!(result.items[1].item_id, steak.id);
        assert_eq!(result.items[1].unit_cost, None);
        // the stored rows match what was returned
        let stored: i64 = conn.query_row("SELECT COUNT(*) FROM sale_items WHERE sale_id = ?1", [&result.sale.id], |r| r.get(0)).unwrap();
        assert_eq!(stored, 2);
    }

    #[test]
    fn list_sales_hides_soft_deleted_sales() {
        let mut conn = db();
        let waiter = waiter_service::create_waiter(&conn, "Alex", None, None).unwrap();
        let req = one_line_request(&conn, waiter.id.clone());
        let first = checkout(&mut conn, req).unwrap();
        let req = one_line_request(&conn, waiter.id.clone());
        checkout(&mut conn, req).unwrap();
        conn.execute("UPDATE sales SET deleted_at = datetime('now') WHERE id = ?1", [&first.sale.id]).unwrap();
        let listed = list_sales(&conn, None, None, None, None).unwrap();
        assert_eq!(listed.len(), 1);
        assert_ne!(listed[0].id, first.sale.id);
    }

    #[test]
    fn reversing_stamps_sync_columns_and_a_deleted_sale_is_not_found() {
        let mut conn = db();
        let waiter = waiter_service::create_waiter(&conn, "Alex", None, None).unwrap();
        let settings = settings_service::get_settings(&conn).unwrap();
        let req = one_line_request(&conn, waiter.id.clone());
        let done = checkout(&mut conn, req).unwrap();
        let reversed = reverse_sale(&conn, &done.sale.id).unwrap();
        assert!(reversed.is_reversed);
        assert_eq!(reversed.device_id, settings.device_id);
        assert_eq!(reversed.restaurant_id, settings.restaurant_id);

        let req = one_line_request(&conn, waiter.id.clone());
        let other = checkout(&mut conn, req).unwrap();
        conn.execute("UPDATE sales SET deleted_at = datetime('now') WHERE id = ?1", [&other.sale.id]).unwrap();
        assert!(matches!(reverse_sale(&conn, &other.sale.id), Err(AppError::NotFound(_))));
    }

    // ---- integer money (P1-59) ----

    fn item_in_minor(conn: &Connection, name: &str, price: Minor, cost: Option<Minor>) -> crate::models::Item {
        inventory_service::create_item(conn, NewItem {
            category_id: None,
            name: name.into(),
            item_type: if cost.is_some() { ItemType::ReadyMade } else { ItemType::Cookable },
            purchase_cost: cost,
            selling_price: price,
        }).unwrap()
    }

    #[test]
    fn many_small_lines_add_up_exactly() {
        // 0.10 x 3 as floats gives 0.30000000000000004; in minor units it is exactly 30.
        let mut conn = db();
        let waiter = waiter_service::create_waiter(&conn, "Alex", None, None).unwrap();
        let tea = item_in_minor(&conn, "Tea", 10, Some(3));
        let bun = item_in_minor(&conn, "Bun", 20, Some(7));
        let result = checkout(&mut conn, CheckoutRequest {
            waiter_id: waiter.id.clone(), user_id: None, payment_method: PaymentMethod::Cash,
            lines: vec![
                CartLine { item_id: tea.id.clone(), quantity: 3 },
                CartLine { item_id: bun.id.clone(), quantity: 7 },
            ],
            note: None,
        }).unwrap();
        assert_eq!(result.sale.total_amount, 10 * 3 + 20 * 7);
        assert_eq!(result.sale.total_cost, 3 * 3 + 7 * 7);
        assert_eq!(result.sale.total_profit, result.sale.total_amount - result.sale.total_cost);
        // header equals the sum of its lines, exactly
        let lines_total: Minor = result.items.iter().map(|l| l.line_total).sum();
        let lines_cost: Minor = result.items.iter().map(|l| l.line_cost).sum();
        assert_eq!(result.sale.total_amount, lines_total);
        assert_eq!(result.sale.total_cost, lines_cost);
    }

    #[test]
    fn lines_snapshot_unit_prices_and_stay_integers_in_the_database() {
        let mut conn = db();
        let waiter = waiter_service::create_waiter(&conn, "Alex", None, None).unwrap();
        let cola = item_in_minor(&conn, "Cola", 199, Some(55));
        let steak = item_in_minor(&conn, "Steak", 1250, None);
        let result = checkout(&mut conn, CheckoutRequest {
            waiter_id: waiter.id.clone(), user_id: None, payment_method: PaymentMethod::Card,
            lines: vec![
                CartLine { item_id: cola.id.clone(), quantity: 2 },
                CartLine { item_id: steak.id.clone(), quantity: 1 },
            ],
            note: None,
        }).unwrap();
        assert_eq!(result.items[0].unit_price, 199);
        assert_eq!(result.items[0].unit_cost, Some(55));
        assert_eq!((result.items[0].line_total, result.items[0].line_cost), (398, 110));
        assert_eq!(result.items[1].unit_cost, None);
        assert_eq!((result.items[1].line_total, result.items[1].line_cost), (1250, 0));
        assert_eq!(result.sale.total_amount, 1648);
        assert_eq!(result.sale.total_profit, 1648 - 110);
        // stored as INTEGER, never REAL
        let types: (String, String, String) = conn.query_row(
            "SELECT typeof(total_amount), typeof(total_cost), typeof(total_profit) FROM sales WHERE id = ?1",
            [&result.sale.id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap();
        assert_eq!(types, ("integer".into(), "integer".into(), "integer".into()));
        let line_types: i64 = conn.query_row(
            "SELECT COUNT(*) FROM sale_items WHERE sale_id = ?1 AND typeof(unit_price) = 'integer' AND typeof(line_total) = 'integer' AND typeof(line_cost) = 'integer'",
            [&result.sale.id], |r| r.get(0)).unwrap();
        assert_eq!(line_types, 2);
    }

    #[test]
    fn a_large_cart_is_exact() {
        let mut conn = db();
        let waiter = waiter_service::create_waiter(&conn, "Alex", None, None).unwrap();
        let item = item_in_minor(&conn, "Banquet", 1_999_999, Some(1_000_001));
        let result = checkout(&mut conn, CheckoutRequest {
            waiter_id: waiter.id.clone(), user_id: None, payment_method: PaymentMethod::Cash,
            lines: vec![CartLine { item_id: item.id.clone(), quantity: 100_000 }],
            note: None,
        }).unwrap();
        assert_eq!(result.sale.total_amount, 199_999_900_000);
        assert_eq!(result.sale.total_cost, 100_000_100_000);
        assert_eq!(result.sale.total_profit, 99_999_800_000);
    }

    #[test]
    fn an_overflowing_cart_is_rejected_and_writes_nothing() {
        let mut conn = db();
        let waiter = waiter_service::create_waiter(&conn, "Alex", None, None).unwrap();
        let item = item_in_minor(&conn, "Gold", i64::MAX / 2, Some(1));
        let result = checkout(&mut conn, CheckoutRequest {
            waiter_id: waiter.id.clone(), user_id: None, payment_method: PaymentMethod::Cash,
            lines: vec![CartLine { item_id: item.id.clone(), quantity: 3 }],
            note: None,
        });
        assert!(matches!(result, Err(AppError::Validation(_))));
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM sales", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 0);
    }

    #[test]
    fn a_cart_with_many_distinct_lines_is_exact_and_so_are_repeated_sales() {
        let mut conn = db();
        let waiter = waiter_service::create_waiter(&conn, "Alex", None, None).unwrap();
        let items: Vec<_> = (1..=200)
            .map(|i| item_in_minor(&conn, &format!("Item {i}"), i, Some(1)))
            .collect();
        for _ in 0..25 {
            let result = checkout(&mut conn, CheckoutRequest {
                waiter_id: waiter.id.clone(), user_id: None, payment_method: PaymentMethod::Cash,
                lines: items.iter().map(|i| CartLine { item_id: i.id.clone(), quantity: 3 }).collect(),
                note: None,
            }).unwrap();
            // 3 x (1 + 2 + ... + 200) = 60300
            assert_eq!(result.sale.total_amount, 60_300);
            assert_eq!(result.sale.total_cost, 600);
        }
        let sums: (i64, i64) = conn.query_row(
            "SELECT (SELECT SUM(total_amount) FROM sales), (SELECT SUM(line_total) FROM sale_items)",
            [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!(sums, (25 * 60_300, 25 * 60_300));
    }

    #[test]
    fn lines_that_only_overflow_when_added_are_rejected() {
        let mut conn = db();
        let waiter = waiter_service::create_waiter(&conn, "Alex", None, None).unwrap();
        let items: Vec<_> = (0..3)
            .map(|i| item_in_minor(&conn, &format!("Gold {i}"), i64::MAX / 2, None))
            .collect();
        let result = checkout(&mut conn, CheckoutRequest {
            waiter_id: waiter.id.clone(), user_id: None, payment_method: PaymentMethod::Cash,
            lines: items.iter().map(|i| CartLine { item_id: i.id.clone(), quantity: 1 }).collect(),
            note: None,
        });
        assert!(matches!(result, Err(AppError::Validation(_))));
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM sales", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 0);
    }

    #[test]
    fn checkout_reversal_and_settlement_queue_their_rows_or_nothing() {
        let mut conn = db();
        let waiter = waiter_service::create_waiter(&conn, "Alex", None, None).unwrap();
        let tea = item_in_minor(&conn, "Tea", 10, None);
        let request = || CheckoutRequest {
            waiter_id: waiter.id.clone(), user_id: None, payment_method: PaymentMethod::Cash,
            lines: vec![
                CartLine { item_id: tea.id.clone(), quantity: 1 },
                CartLine { item_id: tea.id.clone(), quantity: 2 },
            ],
            note: None,
        };
        let take = |c: &Connection| -> Vec<String> {
            let rows = crate::sync::queue::pending(c, 100).unwrap();
            c.execute("DELETE FROM sync_queue", []).unwrap();
            rows.into_iter().map(|e| format!("{} {:?}", e.table_name, e.operation)).collect()
        };
        take(&conn);

        let first = checkout(&mut conn, request()).unwrap();
        assert_eq!(take(&conn), ["sales Insert", "sale_items Insert", "sale_items Insert"]);
        reverse_sale(&conn, &first.sale.id).unwrap();
        assert_eq!(take(&conn), ["sales Update"]);
        checkout(&mut conn, request()).unwrap();
        take(&conn);

        conn.execute_batch("CREATE TRIGGER fail_queue BEFORE INSERT ON sync_queue BEGIN SELECT RAISE(ABORT, 'x'); END;").unwrap();
        assert!(checkout(&mut conn, request()).is_err());
        assert!(waiter_service::settle_waiter(&conn, &waiter.id).is_err());
        let state: (i64, i64) = conn.query_row(
            "SELECT COUNT(*), SUM(is_settled) FROM sales", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!(state, (2, 0));
        conn.execute_batch("DROP TRIGGER fail_queue;").unwrap();

        // The reversed sale is unsettled too, so settling touches both.
        assert_eq!(waiter_service::settle_waiter(&conn, &waiter.id).unwrap(), 2);
        assert_eq!(take(&conn), ["sales Update", "sales Update"]);
    }
}
