//! NATRA Restaurant Management — Tauri backend entry point.
//!
//! Responsibilities at startup:
//! 1. Resolve where the local SQLite file lives (per-OS app data dir).
//! 2. Open it and run any pending migrations (see `database::migrations`).
//! 3. Register the connection as managed Tauri state so every command
//!    handler in `commands/` can access it.
//! 4. Verify the stored activation key and cache the verdict (`license::state::LicenseState`).
//! 5. Register the (initially empty) login `session::Session` the same way.

pub mod backup;
pub mod commands;
pub mod database;
pub mod errors;
pub mod ids;
pub mod license;
pub mod money;
pub mod models;
pub mod services;
pub mod session;
pub mod supervise;
pub mod sync;

use database::Db;
use tauri::Manager;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    supervise::install_panic_hook();
    tauri::Builder::default()
        .setup(|app| {
            let app_data_dir = app
                .path()
                .app_data_dir()
                .expect("failed to resolve app data directory");

            std::fs::create_dir_all(&app_data_dir)
                .expect("failed to create app data directory");

            let db_path = app_data_dir.join("natra.db");

            // A release build has no console, so a refused start (a newer database, a failed migration) would be
            // invisible. Leave the reason in a plain file next to the data (P5-18), then stop with the same error.
            let db = match Db::init(&db_path) {
                Ok(db) => db,
                Err(err) => {
                    let _ = std::fs::write(
                        app_data_dir.join("startup-error.txt"),
                        format!("NATRA could not open its data and stopped.\r\n\r\n{err}\r\n\r\nYour data file is {}. Nothing was deleted. Earlier copies are in the backups folder next to it.\r\n", db_path.display()),
                    );
                    return Err(Box::new(err));
                }
            };

            app.manage(db);

            // The activation key is verified again from scratch on every start (P4-12): signature, fields,
            // this computer, expiry and the clock. The verdict is cached here; a missing key shows the
            // activation screen and a bad one (edited, copied, expired, clock set back) locks the app.
            let license_status = license::state::check_startup(
                &app_data_dir,
                license::machine::machine_code(),
                chrono::Utc::now(),
            );
            app.manage(license::state::LicenseState::new(license_status));
            app.manage(license::gate::LicenseDir(app_data_dir.clone()));

            // Nobody is logged in at startup; `login` and `initialize_admin` fill it in; `logout` empties it.
            app.manage(session::Session::new());

            // The sync database password lives in the OS credential store, never in SQLite.
            app.manage(sync::credentials::PasswordStoreState::keyring());

            // Sync is a no-op every tick until Settings > sync_enabled
            // is turned on (see sync::manager::run_once), so it's safe
            // to always start the loop rather than gating it here.
            sync::start_background(app.handle().clone());

            // Same pattern: a no-op every tick until Settings >
            // backup_enabled is turned on (it's on by default).
            backup::start_background(app.handle().clone());
            backup::archive_manager::start_daily(app.handle().clone());

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::license::activation_status,
            commands::license::activate,
            commands::license::machine_code,
            commands::license::save_license_request,
            commands::license::request_license,
            commands::license::link_license_request,
            commands::license::pending_license_request,
            commands::license::check_license_request,
            commands::auth::is_initialized,
            commands::auth::initialize_admin,
            commands::auth::join_restaurant,
            commands::auth::join_with_setup_code,
            commands::auth::login,
            commands::auth::logout,
            commands::auth::change_password,
            commands::auth::confirm_password,
            commands::waiters::create_waiter,
            commands::waiters::list_waiters,
            commands::waiters::set_waiter_active,
            commands::waiters::list_waiter_receivables,
            commands::waiters::list_waiter_receivable_sales,
            commands::waiters::list_waiter_receivable_sale_items,
            commands::waiters::settle_waiter,
            commands::items::create_category,
            commands::items::list_categories,
            commands::items::create_item,
            commands::items::list_items,
            commands::items::set_item_active,
            commands::items::update_item_pricing,
            commands::raw_materials::create_raw_material,
            commands::raw_materials::list_raw_materials,
            commands::raw_materials::record_purchase,
            commands::raw_materials::list_purchases,
            commands::raw_materials::raw_material_total_cost,
            commands::month_closing::get_material_month_closing,
            commands::month_closing::save_material_month_draft,
            commands::month_closing::close_material_month,
            commands::month_closing::reopen_material_month,
            commands::expenses::create_expense,
            commands::expenses::list_expenses,
            commands::expenses::calculate_profit,
            commands::pos::checkout,
            commands::pos::list_sales,
            commands::pos::reverse_sale,
            commands::reports::monthly_report,
            commands::reports::monthly_estimated_profit,
            commands::reports::product_performance,
            commands::reports::sales_mix,
            commands::reports::cash_flow_by_year,
            commands::dashboard::dashboard_summary,
            commands::settings::get_settings,
            commands::settings::update_general_settings,
            commands::settings::save_sync_config,
            commands::settings::test_sync_connection,
            commands::settings::clear_sync_config,
            commands::settings::sync_config_status,
            commands::settings::import_sync_ca,
            commands::settings::enable_sync,
            commands::settings::disable_sync,
            commands::settings::sync_now,
            commands::settings::sync_status,
            commands::settings::sync_queue_status,
            commands::settings::sync_problems,
            commands::settings::retry_failed_sync,
            commands::settings::export_setup_code,
            commands::backup::backup_status,
            commands::backup::backup_now,
            commands::backup::set_backup_enabled,
            commands::backup::export_transaction_archive,
            commands::backup::list_transaction_archives,
            commands::backup::download_transaction_archive,
            commands::backup::download_transaction_archive_pdf,
        ])
        .run(tauri::generate_context!())
        .expect("error while running NATRA");
}
