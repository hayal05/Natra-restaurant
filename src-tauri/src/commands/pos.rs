//! Tauri commands for the point-of-sale: checkout and sales history.

use rusqlite::Connection;
use tauri::State;
use crate::license::gate::{recheck_at_checkout, require_license, LicenseDir};
use crate::license::machine::machine_code;
use crate::license::state::LicenseState;
use crate::session::{require_session, Session, UserSession};

use crate::database::Db;
use crate::errors::AppResult;
use crate::models::Sale;
use crate::services::sales_service::{self, CheckoutRequest, CheckoutResult};

/// Ring up a sale. Atomic: if any cart line is invalid, nothing is
/// written — see `sales_service::checkout`. The sale is recorded under the
/// logged-in user; a user id sent by the frontend is ignored (P1-88).
#[tauri::command]
pub fn checkout(
    license: State<LicenseState>,
    license_dir: State<LicenseDir>,
    session: State<Session>,
    db: State<Db>,
    req: CheckoutRequest,
) -> AppResult<CheckoutResult> {
    // Re-verification point 2 (P4-13): straight from the license file, not from the cached verdict.
    recheck_at_checkout(&license, &license_dir.0, machine_code(), chrono::Utc::now())?;
    let user = require_session(&session)?;
    let mut conn = db.lock();
    checkout_as(&mut conn, &user, req)
}

/// The command's logic without Tauri state: the sale's `user_id` is always the
/// session user, whatever the request carried.
pub(crate) fn checkout_as(conn: &mut Connection, user: &UserSession, mut req: CheckoutRequest) -> AppResult<CheckoutResult> {
    req.user_id = Some(user.user_id.clone());
    sales_service::checkout(conn, req)
}

/// `from`/`to` bound the search to a `created_at` window (inclusive), so
/// the frontend can ask for a single day or an arbitrary date range; both
/// are optional and `limit` is too — see `sales_service::list_sales`.
#[tauri::command]
pub fn list_sales(
    license: State<LicenseState>,
    session: State<Session>,
    db: State<Db>,
    waiter_id: Option<String>,
    from: Option<String>,
    to: Option<String>,
    limit: Option<i64>,
) -> AppResult<Vec<Sale>> {
    require_license(&license)?;
    require_session(&session)?;
    let conn = db.lock();
    sales_service::list_sales(&conn, waiter_id.as_deref(), from.as_deref(), to.as_deref(), limit)
}

/// Void a sale, but only within `sales_service::REVERSAL_WINDOW_HOURS` of
/// when it was made. The sale row stays in history (for audit) but is
/// excluded from all revenue/cost/profit figures and waiter receivables.
/// `sale_id` is the sale's UUID string (Tauri arg name unchanged: `saleId`).
#[tauri::command]
pub fn reverse_sale(license: State<LicenseState>, session: State<Session>, db: State<Db>, sale_id: String) -> AppResult<Sale> {
    require_license(&license)?;
    require_session(&session)?;
    let conn = db.lock();
    sales_service::reverse_sale(&conn, &sale_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::migrations;
    use crate::models::item::ItemType;
    use crate::models::PaymentMethod;
    use crate::services::inventory_service::{self, NewItem};
    use crate::services::sales_service::CartLine;
    use crate::services::{auth_service, waiter_service};

    fn setup() -> (Connection, UserSession, String, String) {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        migrations::run(&conn).unwrap();
        let admin = auth_service::initialize_admin(&mut conn, "admin", "supersecret", "Owner").unwrap();
        let waiter = waiter_service::create_waiter(&conn, "Alex", None, None).unwrap();
        let cola = inventory_service::create_item(&conn, NewItem {
            category_id: None, name: "Cola".into(), item_type: ItemType::ReadyMade,
            purchase_cost: Some(50), selling_price: 200,
        }).unwrap();
        (conn, UserSession::from_user(&admin), waiter.id, cola.id)
    }

    fn request(waiter_id: &str, item_id: &str, user_id: Option<&str>) -> CheckoutRequest {
        CheckoutRequest {
            waiter_id: waiter_id.to_string(),
            user_id: user_id.map(str::to_string),
            payment_method: PaymentMethod::Cash,
            lines: vec![CartLine { item_id: item_id.to_string(), quantity: 1 }],
            note: None,
        }
    }

    fn stored_user_id(conn: &Connection, sale_id: &str) -> Option<String> {
        conn.query_row("SELECT user_id FROM sales WHERE id = ?1", [sale_id], |r| r.get(0)).unwrap()
    }

    #[test]
    fn the_sale_is_recorded_under_the_session_user() {
        let (mut conn, user, waiter, cola) = setup();
        let result = checkout_as(&mut conn, &user, request(&waiter, &cola, None)).unwrap();
        assert_eq!(stored_user_id(&conn, &result.sale.id), Some(user.user_id.clone()));
    }

    #[test]
    fn a_user_id_in_the_request_is_overridden() {
        let (mut conn, user, waiter, cola) = setup();
        // A forged id would break the foreign key if it were used.
        let result = checkout_as(&mut conn, &user, request(&waiter, &cola, Some("forged-user-id"))).unwrap();
        assert_eq!(stored_user_id(&conn, &result.sale.id), Some(user.user_id.clone()));
    }

    #[test]
    fn user_id_sent_as_json_is_dropped_at_the_boundary() {
        let json = serde_json::json!({
            "waiter_id": "w1",
            "user_id": "forged-user-id",
            "payment_method": "cash",
            "lines": [{ "item_id": "i1", "quantity": 2 }],
            "note": null
        });
        let req: CheckoutRequest = serde_json::from_value(json).unwrap();
        assert_eq!(req.user_id, None);
        assert_eq!(req.waiter_id, "w1");
        assert_eq!(req.lines.len(), 1);
    }

    #[test]
    fn a_json_request_without_user_id_still_parses() {
        let json = serde_json::json!({
            "waiter_id": "w1", "payment_method": "card",
            "lines": [{ "item_id": "i1", "quantity": 1 }], "note": null
        });
        assert!(serde_json::from_value::<CheckoutRequest>(json).is_ok());
    }

    #[test]
    fn a_refused_sale_writes_nothing() {
        let (mut conn, user, waiter, _cola) = setup();
        let before: i64 = conn.query_row("SELECT COUNT(*) FROM sales", [], |r| r.get(0)).unwrap();
        assert!(checkout_as(&mut conn, &user, request(&waiter, "missing-item", None)).is_err());
        let after: i64 = conn.query_row("SELECT COUNT(*) FROM sales", [], |r| r.get(0)).unwrap();
        assert_eq!(before, after);
    }
}
