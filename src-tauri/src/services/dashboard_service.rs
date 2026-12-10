//! Dashboard aggregation.
//!
//! The dashboard page needs several figures at once (today's numbers,
//! this month's numbers, who owes what, what's selling). Rather than
//! have the frontend fire off half a dozen separate commands, this
//! service composes the existing `financial_service`, `report_service`,
//! and `waiter_service` building blocks into one payload.

use chrono::{Datelike, NaiveDate, Utc};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use crate::errors::{AppError, AppResult};
use crate::money::Minor;
use crate::services::financial_service::{self, ProfitSummary};
use crate::services::report_service::{self, DailyTrendEntry, MonthlyCostRevenueEntry, ProductPerformance, SalesMixEntry};
use crate::services::waiter_service::{self, WaiterReceivable};

// `sales.created_at` (and `expense_date` / `purchase_date`) are stamped by
// SQLite's `datetime('now')`, which is always UTC. The boundaries we compare
// against here must therefore also be in UTC - using the machine's local
// time (as this used to) would misclassify sales made in the first few
// hours of a new day/month for any restaurant not on UTC.
fn today_range() -> (String, String) {
    let today = Utc::now().date_naive();
    (format!("{today} 00:00:00"), format!("{today} 23:59:59"))
}

fn this_month_range() -> AppResult<(String, String)> {
    let now = Utc::now().date_naive();
    let start = NaiveDate::from_ymd_opt(now.year(), now.month(), 1)
        .ok_or_else(|| AppError::Internal("failed to compute month start".into()))?;
    Ok((format!("{start} 00:00:00"), format!("{now} 23:59:59")))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DashboardSummary {
    pub today: ProfitSummary,
    pub this_month: ProfitSummary,
    pub waiter_receivables: Vec<WaiterReceivable>,
    /// Minor units: the exact sum of every waiter's receivable.
    pub total_receivable: Minor,
    pub top_products_today: Vec<ProductPerformance>,
    pub sales_mix_this_month: Vec<SalesMixEntry>,
    pub revenue_profit_trend: Vec<DailyTrendEntry>,
    pub cost_revenue_by_month: Vec<MonthlyCostRevenueEntry>,
}

const TREND_DAYS: i64 = 14;
const COST_REVENUE_MONTHS: u32 = 6;

pub fn summary(conn: &Connection) -> AppResult<DashboardSummary> {
    let (today_start, today_end) = today_range();
    let (month_start, month_end) = this_month_range()?;
    let today = financial_service::calculate_profit(conn, Some(&today_start), Some(&today_end))?;
    let this_month = financial_service::calculate_profit(conn, Some(&month_start), Some(&month_end))?;
    let waiter_receivables = waiter_service::list_receivables(conn)?;
    let total_receivable: Minor = waiter_receivables
        .iter()
        .try_fold(0, |acc: Minor, r| acc.checked_add(r.receivable))
        .ok_or_else(|| AppError::Validation("the receivable amount is too large to calculate".into()))?;
    let mut top_products_today = report_service::product_performance(conn, Some(&today_start), Some(&today_end))?;
    top_products_today.truncate(5);
    let mut sales_mix_this_month = report_service::sales_mix(conn, Some(&month_start), Some(&month_end))?;
    sales_mix_this_month.truncate(5);
    let revenue_profit_trend = report_service::daily_profit_trend(conn, TREND_DAYS)?;
    let cost_revenue_by_month = report_service::monthly_cost_revenue_trend(conn, COST_REVENUE_MONTHS)?;
    Ok(DashboardSummary { today, this_month, waiter_receivables, total_receivable, top_products_today, sales_mix_this_month, revenue_profit_trend, cost_revenue_by_month })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::migrations;
    use crate::models::item::ItemType;
    use crate::models::PaymentMethod;
    use crate::services::inventory_service::{self, NewItem};
    use crate::services::sales_service::{checkout, CartLine, CheckoutRequest};

    fn db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        migrations::run(&conn).unwrap();
        conn
    }

    #[test]
    fn summary_reflects_a_sale_made_today() {
        let mut conn = db();
        let waiter = crate::services::waiter_service::create_waiter(&conn, "Alex", None, None).unwrap();
        let cola = inventory_service::create_item(&conn, NewItem {
            category_id: None,
            name: "Cola".into(),
            item_type: ItemType::ReadyMade,
            purchase_cost: Some(50),
            selling_price: 200,
        }).unwrap();
        checkout(&mut conn, CheckoutRequest {
            waiter_id: waiter.id.clone(),
            user_id: None,
            payment_method: PaymentMethod::Cash,
            lines: vec![CartLine { item_id: cola.id.clone(), quantity: 4 }],
            note: None,
        }).unwrap();
        let summary = summary(&conn).unwrap();
        // 4 x 2.00 = 800 minor units; cost 4 x 0.50 = 200
        assert_eq!(summary.today.sales, 800);
        assert_eq!(summary.today.ready_made_costs, 200);
        assert_eq!(summary.today.profit, 600);
        assert_eq!(summary.this_month.sales, 800);
        assert_eq!(summary.total_receivable, 800);
        assert_eq!(summary.waiter_receivables[0].receivable, 800);
        assert_eq!(summary.top_products_today[0].total_sales, 800);
        assert!((summary.sales_mix_this_month[0].percentage_of_sales - 100.0).abs() < 1e-9);
        assert_eq!(summary.revenue_profit_trend.len(), TREND_DAYS as usize);
        assert_eq!(summary.revenue_profit_trend.last().unwrap().revenue, 800);
        assert_eq!(summary.cost_revenue_by_month.last().unwrap().cost, 200);
        assert_eq!(summary.waiter_receivables.len(), 1);
        assert_eq!(summary.top_products_today.len(), 1);
        assert_eq!(summary.sales_mix_this_month.len(), 1);
    }
}
