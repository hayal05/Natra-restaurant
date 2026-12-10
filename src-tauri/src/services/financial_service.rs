//! Expenses and the profit formula.
//!
//! Profit = Sales - Ready-Made Costs - Raw-Material Costs - Other Expenses
//!
//! All money here is integer minor units (`crate::money::Minor`): sums are
//! exact integer sums done by SQLite, and the profit is plain integer
//! subtraction (overflow is reported, never wrapped).

use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use crate::errors::{AppError, AppResult};
use crate::ids::new_id;
use crate::models::Expense;
use crate::money::Minor;
use crate::services::{raw_material_service, settings_service};
use crate::sync::{queue::Operation, record_change};

pub fn create_expense(conn: &Connection, category: &str, description: Option<&str>, amount: Minor, expense_date: Option<&str>, note: Option<&str>) -> AppResult<Expense> {
    if category.trim().is_empty() { return Err(AppError::Validation("expense category is required".into())); }
    if amount <= 0 { return Err(AppError::Validation("expense amount must be greater than zero".into())); }
    let settings = settings_service::get_settings(conn)?;
    let id = new_id();
    let tx = conn.unchecked_transaction()?;
    match expense_date {
        Some(date) => { tx.execute("INSERT INTO expenses (id, category, description, amount, expense_date, note, restaurant_id, device_id) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)", rusqlite::params![id, category, description, amount, date, note, settings.restaurant_id, settings.device_id])?; }
        None => { tx.execute("INSERT INTO expenses (id, category, description, amount, note, restaurant_id, device_id) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)", rusqlite::params![id, category, description, amount, note, settings.restaurant_id, settings.device_id])?; }
    }
    record_change(&tx, "expenses", &id, Operation::Insert)?;
    let expense = tx.query_row("SELECT * FROM expenses WHERE id = ?1", [&id], Expense::from_row)?;
    tx.commit()?;
    Ok(expense)
}

pub fn list_expenses(conn: &Connection, from: Option<&str>, to: Option<&str>) -> AppResult<Vec<Expense>> {
    // Keep the prepared statement alive for the whole query_map/collect operation.
    // Returning from each match arm avoids borrowing the statement across the
    // outer match expression on newer Rust/rusqlite combinations.
    match (from, to) {
        (Some(f), Some(t)) => {
            let mut stmt = conn.prepare("SELECT * FROM expenses WHERE deleted_at IS NULL AND expense_date BETWEEN ?1 AND ?2 ORDER BY expense_date DESC, id DESC")?;
            let rows = stmt
                .query_map(rusqlite::params![f, t], Expense::from_row)?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        }
        _ => {
            let mut stmt = conn.prepare("SELECT * FROM expenses WHERE deleted_at IS NULL ORDER BY expense_date DESC, id DESC")?;
            let rows = stmt
                .query_map([], Expense::from_row)?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProfitSummary { pub sales: Minor, pub ready_made_costs: Minor, pub raw_material_costs: Minor, pub other_expenses: Minor, pub profit: Minor }

pub fn calculate_profit(conn: &Connection, from: Option<&str>, to: Option<&str>) -> AppResult<ProfitSummary> {
    // is_reversed = 0 excludes voided sales (see sales_service::reverse_sale)
    // from every revenue/cost figure.
    let (sales, ready_made_costs): (Minor, Minor) = match (from, to) {
        (Some(f), Some(t)) => conn.query_row("SELECT COALESCE(SUM(total_amount),0), COALESCE(SUM(total_cost),0) FROM sales WHERE deleted_at IS NULL AND is_reversed = 0 AND created_at BETWEEN ?1 AND ?2", [f, t], |row| Ok((row.get(0)?, row.get(1)?)))?,
        _ => conn.query_row("SELECT COALESCE(SUM(total_amount),0), COALESCE(SUM(total_cost),0) FROM sales WHERE deleted_at IS NULL AND is_reversed = 0", [], |row| Ok((row.get(0)?, row.get(1)?)))?,
    };
    let raw_material_costs = raw_material_service::total_cost(conn, from, to)?;
    let other_expenses: Minor = match (from, to) {
        (Some(f), Some(t)) => conn.query_row("SELECT COALESCE(SUM(amount),0) FROM expenses WHERE deleted_at IS NULL AND expense_date BETWEEN ?1 AND ?2", [f, t], |row| row.get(0))?,
        _ => conn.query_row("SELECT COALESCE(SUM(amount),0) FROM expenses WHERE deleted_at IS NULL", [], |row| row.get(0))?,
    };
    let profit = sales
        .checked_sub(ready_made_costs)
        .and_then(|p| p.checked_sub(raw_material_costs))
        .and_then(|p| p.checked_sub(other_expenses))
        .ok_or_else(|| AppError::Validation("the profit amount is too large to calculate".into()))?;
    Ok(ProfitSummary { sales, ready_made_costs, raw_material_costs, other_expenses, profit })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::migrations;
    use crate::models::PaymentMethod;
    use crate::services::inventory_service::{self, NewItem};
    use crate::services::sales_service::{checkout, CartLine, CheckoutRequest};
    use crate::services::waiter_service;
    use crate::models::item::ItemType;

    fn db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        migrations::run(&conn).unwrap();
        conn
    }

    #[test]
    fn full_profit_formula_matches_hand_calculation() {
        let mut conn = db();
        let waiter = waiter_service::create_waiter(&conn, "Alex", None, None).unwrap();
        let cola = inventory_service::create_item(&conn, NewItem { category_id: None, name: "Cola".into(), item_type: ItemType::ReadyMade, purchase_cost: Some(50), selling_price: 200 }).unwrap();
        let chicken = inventory_service::create_item(&conn, NewItem { category_id: None, name: "Grilled Chicken".into(), item_type: ItemType::Cookable, purchase_cost: None, selling_price: 800 }).unwrap();
        checkout(&mut conn, CheckoutRequest { waiter_id: waiter.id.clone(), user_id: None, payment_method: PaymentMethod::Cash, lines: vec![CartLine { item_id: cola.id.clone(), quantity: 3 }, CartLine { item_id: chicken.id.clone(), quantity: 2 }], note: None }).unwrap();
        let chicken_material = raw_material_service::create_raw_material(&conn, "Chicken", "kg").unwrap();
        raw_material_service::record_purchase(&conn, &chicken_material.id, 2.0, 300, None, None).unwrap();
        create_expense(&conn, "Utilities", Some("Electricity"), 450, None, None).unwrap();
        let summary = calculate_profit(&conn, None, None).unwrap();
        assert_eq!(summary.sales, 2200);
        assert_eq!(summary.ready_made_costs, 150);
        assert_eq!(summary.raw_material_costs, 600);
        assert_eq!(summary.other_expenses, 450);
        assert_eq!(summary.profit, 1000);
    }

    #[test]
    fn zero_amount_expense_is_rejected() {
        let conn = db();
        let result = create_expense(&conn, "Rent", None, 0, None, None);
        assert!(result.is_err());
    }

    #[test]
    fn expenses_use_uuids_and_deleted_ones_are_hidden_everywhere() {
        let conn = db();
        let keep = create_expense(&conn, "Rent", None, 1000, Some("2026-01-05 00:00:00"), None).unwrap();
        let gone = create_expense(&conn, "Fuel", Some("van"), 500, None, Some("n")).unwrap();
        assert_eq!(keep.id.len(), 36);
        assert_ne!(keep.id, gone.id);
        assert!(keep.deleted_at.is_none());
        assert_eq!(list_expenses(&conn, None, None).unwrap().len(), 2);
        assert_eq!(calculate_profit(&conn, None, None).unwrap().other_expenses, 1500);
        conn.execute("UPDATE expenses SET deleted_at = datetime('now') WHERE id = ?1", [&gone.id]).unwrap();
        let all = list_expenses(&conn, None, None).unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].id, keep.id);
        assert_eq!(list_expenses(&conn, Some("2000-01-01"), Some("2100-01-01")).unwrap().len(), 1);
        assert_eq!(calculate_profit(&conn, None, None).unwrap().other_expenses, 1000);
        assert_eq!(calculate_profit(&conn, Some("2000-01-01"), Some("2100-01-01")).unwrap().other_expenses, 1000);
    }

    #[test]
    fn negative_expense_is_rejected() {
        let conn = db();
        assert!(matches!(create_expense(&conn, "Rent", None, -5, None, None), Err(AppError::Validation(_))));
        assert!(list_expenses(&conn, None, None).unwrap().is_empty());
    }

    #[test]
    fn expense_is_stored_as_an_integer_in_minor_units() {
        let conn = db();
        let e = create_expense(&conn, "Rent", None, 1999, None, None).unwrap();
        assert_eq!(e.amount, 1999);
        let kind: String = conn.query_row("SELECT typeof(amount) FROM expenses WHERE id = ?1", [&e.id], |r| r.get(0)).unwrap();
        assert_eq!(kind, "integer");
    }

    #[test]
    fn many_small_amounts_add_up_exactly_without_float_drift() {
        let conn = db();
        // 0.1 + 0.2 style amounts: 1000 expenses of 0.10 must total exactly 100.00.
        for _ in 0..1000 {
            create_expense(&conn, "Misc", None, 10, None, None).unwrap();
        }
        let summary = calculate_profit(&conn, None, None).unwrap();
        assert_eq!(summary.other_expenses, 10_000);
        assert_eq!(summary.profit, -10_000);
    }

    #[test]
    fn profit_is_scoped_by_date_and_reversed_sales_are_excluded() {
        let mut conn = db();
        let waiter = waiter_service::create_waiter(&conn, "Sam", None, None).unwrap();
        let tea = inventory_service::create_item(&conn, NewItem { category_id: None, name: "Tea".into(), item_type: ItemType::ReadyMade, purchase_cost: Some(30), selling_price: 100 }).unwrap();
        let req = |q| CheckoutRequest { waiter_id: waiter.id.clone(), user_id: None, payment_method: PaymentMethod::Cash, lines: vec![CartLine { item_id: tea.id.clone(), quantity: q }], note: None };
        checkout(&mut conn, req(2)).unwrap(); // sales 200, cost 60
        let voided = checkout(&mut conn, req(5)).unwrap(); // sales 500, cost 150 (reversed below)
        conn.execute("UPDATE sales SET is_reversed = 1 WHERE id = ?1", [&voided.sale.id]).unwrap();
        create_expense(&conn, "Rent", None, 25, Some("2026-01-05 00:00:00"), None).unwrap();
        let all = calculate_profit(&conn, None, None).unwrap();
        assert_eq!((all.sales, all.ready_made_costs, all.other_expenses, all.profit), (200, 60, 25, 115));
        // expense is outside the range of "today" sales; sales are inside a wide range only
        let jan = calculate_profit(&conn, Some("2026-01-01"), Some("2026-01-31")).unwrap();
        assert_eq!((jan.sales, jan.other_expenses, jan.profit), (0, 25, -25));
    }

    #[test]
    fn creating_an_expense_queues_one_outbox_row_or_nothing() {
        let conn = db();
        let queued = || crate::sync::queue::pending(&conn, 100).unwrap();

        let expense = create_expense(&conn, "Utilities", None, 450, None, None).unwrap();
        create_expense(&conn, "Rent", None, 900, Some("2026-01-15 00:00:00"), None).unwrap();
        assert_eq!(queued().len(), 2);
        assert_eq!((queued()[0].table_name.as_str(), &queued()[0].record_id), ("expenses", &expense.id));

        // If queuing fails, the expense must roll back with it.
        conn.execute_batch("CREATE TRIGGER fail_queue BEFORE INSERT ON sync_queue BEGIN SELECT RAISE(ABORT, 'x'); END;").unwrap();
        assert!(create_expense(&conn, "Ghost", None, 1, None, None).is_err());
        assert_eq!((list_expenses(&conn, None, None).unwrap().len(), queued().len()), (2, 2));
    }
}
