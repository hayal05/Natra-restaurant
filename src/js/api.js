import { isNotLoggedIn } from "./utils/session.js";
import { isLicenseProblem } from "./utils/license.js";

// Called (once per failing call) when the backend says nobody is logged in
// (P1-92). app.js registers it; it sends the person back to the login screen.
let onNotLoggedIn = null;
export function setNotLoggedInHandler(fn) {
  onNotLoggedIn = fn;
}

// Called when the backend says the app has no valid license ("license required" / "license locked: <code>",
// P4-13/P4-14). app.js registers it; it sends the person to the activation screen.
let onLicenseProblem = null;
export function setLicenseProblemHandler(fn) {
  onLicenseProblem = fn;
}

function invoke(cmd, args) {
  if (!window.__TAURI__) return Promise.reject("Tauri bridge is not available in this context.");
  return window.__TAURI__.core.invoke(cmd, args).catch((err) => {
    if (isNotLoggedIn(err) && onNotLoggedIn) onNotLoggedIn();
    if (isLicenseProblem(err) && onLicenseProblem) onLicenseProblem(err);
    throw err; // callers still see the error
  });
}

// Activation (no login and no license needed for these three).
export const license = {
  // {status: "no_key" | "active" | "locked", lock_code, customer, license_id, issued, expires}. Cached verdict, no disk.
  status: () => invoke("activation_status"),
  // Verifies the pasted key first; only a good key is saved. Resolves to the new status; a refused key rejects
  // with "validation error: license: <code>" and changes nothing.
  activate: (key) => invoke("activate", { key }),
  // This computer's machine code, XXXX-XXXX-XXXX-XXXX.
  machineCode: () => invoke("machine_code"),
  // Saves the request text (see utils/license-request.js) as natra-license-request.txt in Downloads; never
  // overwrites. Resolves {path, filename}.
  saveRequest: (text) => invoke("save_license_request", { text }),
  // Sends the request to the license website (machine code + restaurant + contact) and keeps the request
  // id + token on this computer. Resolves {request_id}. Rejects with "validation error: license request:
  // <code>" (codes: invalid: <sentence>, machine_id, offline, timeout, too_big, network, rate_limited,
  // refused, bad_response, storage).
  // Fallback: the request was made on the website; paste its request id + status token. Replaces any stored
  // ticket. Resolves {request_id}; rejects with "validation error: license request: invalid: <sentence>".
  linkRequest: (requestId, statusToken) => invoke("link_license_request", { requestId, statusToken }),
  // The request waiting for approval on this computer: {request_id} or null. Never includes the token.
  pendingRequest: () => invoke("pending_license_request"),
  // "Check approval": asks the website about the stored request. Resolves
  // {status: "pending" | "approved" | "rejected" | "unknown", reason, activated, key_error, activation}.
  // On "approved" the backend verifies the returned key itself (signature, this computer, expiry, clock) and
  // saves it only if it passes: `activated` is true then (and `activation` holds the license facts, the app is
  // unlocked). "approved" with `activated: false` + `key_error` (bad_signature, wrong_machine, expired,
  // clock_rolled_back, storage, ...) means the key the server sent was refused locally and nothing changed.
  // The key never reaches the screen. Rejects with "validation error: license request: <code>" (no_request,
  // offline, timeout, too_big, network, rate_limited, bad_response, machine_id).
  checkRequest: () => invoke("check_license_request"),
  requestOnline: (restaurant, contact) => invoke("request_license", { restaurant, contact }),
};

export const auth = {
  isInitialized: () => invoke("is_initialized"),
  initializeAdmin: (username, password, fullName) => invoke("initialize_admin", { username, password, fullName }),
  // Join existing restaurant (new installation only). caBytes: Uint8Array of the CA file, or null
  // to use the one imported earlier. Resolves {restaurant_id, pulled, users}.
  joinRestaurant: (host, port, dbname, user, password, restaurantId, caBytes) =>
    invoke("join_restaurant", { host, port, dbname, user, password, restaurantId, caBytes: caBytes ? Array.from(caBytes) : null }),
  // Join with a SETUP CODE (made by settings.exportSetupCode on the first computer) and its
  // passphrase. New installation only. Resolves {restaurant_id, pulled, users}; a wrong
  // passphrase or damaged code rejects with "wrong passphrase, or the setup code is damaged".
  joinWithSetupCode: (code, passphrase) => invoke("join_with_setup_code", { code, passphrase }),
  login: (username, password) => invoke("login", { username, password }),
  logout: () => invoke("logout"),
  changePassword: (currentPassword, newPassword) => invoke("change_password", { currentPassword, newPassword }),
  // Re-ask for the logged-in user's password (Settings > Sync opens only after it). Resolves
  // when right; a wrong one rejects with "password is incorrect" and counts toward the lockout.
  confirmPassword: (password) => invoke("confirm_password", { password }),
};

export const waiters = {
  create: (fullName, phone, profilePhoto) => invoke("create_waiter", { fullName, phone: phone ?? null, profilePhoto: profilePhoto ?? null }),
  list: (onlyActive) => invoke("list_waiters", { onlyActive }),
  setActive: (waiterId, isActive) => invoke("set_waiter_active", { waiterId, isActive }),
  listReceivables: () => invoke("list_waiter_receivables"),
  listReceivableSales: (waiterId) => invoke("list_waiter_receivable_sales", { waiterId }),
  listReceivableSaleItems: (waiterId) => invoke("list_waiter_receivable_sale_items", { waiterId }),
  settle: (waiterId) => invoke("settle_waiter", { waiterId }),
};

export const items = {
  createCategory: (name, description) => invoke("create_category", { name, description: description ?? null }),
  listCategories: () => invoke("list_categories"),
  create: (newItem) => invoke("create_item", { newItem }),
  list: (filter) => invoke("list_items", { filter }),
  setActive: (itemId, isActive) => invoke("set_item_active", { itemId, isActive }),
  updatePricing: (itemId, sellingPrice, purchaseCost) => invoke("update_item_pricing", { itemId, sellingPrice, purchaseCost: purchaseCost ?? null }),
};

export const rawMaterials = {
  create: (name, unit) => invoke("create_raw_material", { name, unit }),
  list: (onlyActive) => invoke("list_raw_materials", { onlyActive }),
  recordPurchase: (rawMaterialId, quantity, unitCost, supplier, note) => invoke("record_purchase", { rawMaterialId, quantity, unitCost, supplier: supplier ?? null, note: note ?? null }),
  listPurchases: (rawMaterialId) => invoke("list_purchases", { rawMaterialId: rawMaterialId ?? null }),
  totalCost: (from, to) => invoke("raw_material_total_cost", { from: from ?? null, to: to ?? null }),
};

export const monthClosing = {
  get: (month) => invoke("get_material_month_closing", { month }),
  saveDraft: (month, remaining) => invoke("save_material_month_draft", { month, remaining }),
  close: (month) => invoke("close_material_month", { month }),
  reopen: (month, reason) => invoke("reopen_material_month", { month, reason }),
};

export const expenses = {
  create: (category, description, amount, expenseDate, note) => invoke("create_expense", { category, description: description ?? null, amount, expenseDate: expenseDate ?? null, note: note ?? null }),
  list: (from, to) => invoke("list_expenses", { from: from ?? null, to: to ?? null }),
  calculateProfit: (from, to) => invoke("calculate_profit", { from: from ?? null, to: to ?? null }),
};

export const pos = {
  checkout: (req) => invoke("checkout", { req }),
  listSales: (waiterId, from, to, limit) => invoke("list_sales", { waiterId: waiterId ?? null, from: from ?? null, to: to ?? null, limit: limit ?? null }),
  reverseSale: (saleId) => invoke("reverse_sale", { saleId }),
};

export const reports = {
  monthly: (year, month) => invoke("monthly_report", { year, month }),
  monthlyEstimated: (year, month) => invoke("monthly_estimated_profit", { year, month }),
  productPerformance: (from, to) => invoke("product_performance", { from: from ?? null, to: to ?? null }),
  salesMix: (from, to) => invoke("sales_mix", { from: from ?? null, to: to ?? null }),
  cashFlowByYear: (year) => invoke("cash_flow_by_year", { year }),
};

export const dashboard = { summary: () => invoke("dashboard_summary") };
export const settings = {
  get: () => invoke("get_settings"),
  updateGeneral: (restaurantName, currency) => invoke("update_general_settings", { restaurantName, currency }),
  // password: a string replaces the stored one, null/undefined keeps it. Resolves to {host, port, dbname, user}.
  saveSyncConfig: (host, port, dbname, user, password) =>
    invoke("save_sync_config", { host, port, dbname, user, password: password ?? null }),
  // Tests the typed values (nothing is saved). password: null/undefined = use the stored one.
  // Resolves to {connected, schema_version, required_schema_version, schema_ok, can_push, can_pull,
  // ok, problems: [], excess_privileges: []}; rejects with a readable message when it cannot connect.
  testSyncConnection: (host, port, dbname, user, password) =>
    invoke("test_sync_connection", { host, port, dbname, user, password: password ?? null }),
  // Forgets the saved connection + its password (system credential store) and switches sync off.
  // {sync_enabled, config: {host, port, dbname, user} | null, has_password, ca: "missing"|"ready"|"invalid",
  //  credential_store_error, ready}. Never contains the password.
  syncConfigStatus: () => invoke("sync_config_status"),
  // Stores the CA certificate the person picked (bytes of the file: PEM or DER) in the app data
  // folder. Resolves to {certificates, stored_bytes}; rejects with a readable message if the file
  // is not a usable CA certificate (the previous import stays).
  importSyncCa: (fileBytes) => invoke("import_sync_ca", { fileBytes: Array.from(fileBytes) }),
  clearSyncConfig: () => invoke("clear_sync_config"),
  // Switches sync on. Refused until the connection, its password and the certificate are all
  // saved; the screen tests the saved connection first. Resolves to the new settings.
  enableSync: () => invoke("enable_sync"),
  disableSync: () => invoke("disable_sync"),
  syncNow: () => invoke("sync_now"),
  // For the header indicator: {enabled, running, storage: null | {level: "ok"|"warning"|"critical",
  // used_bytes, limit_bytes, percent, change_log_bytes, checked_at_unix}, last: null | {at_unix,
  // pushed, rejected, pulled, pending, failed, error, stop_code, offline, kind}}. `storage` is the
  // hourly cloud-size check (P5-11; null while sync is off or before the first check).
  // `kind` (null when the cycle completed):
  // "credentials" | "certificate" | "app_update" | "database_update" | "offline" | "other".
  // Read-only and cheap.
  syncStatus: () => invoke("sync_status"),
  syncQueueStatus: () => invoke("sync_queue_status"),
  // Entries that could not be synced, with a plain sentence each:
  // [{queue_id, table_name, record_id, operation, parked, attempts, code, message, technical, created_at}]
  syncProblems: () => invoke("sync_problems"),
  // "Try again": parked entries go back to pending. Resolves to how many were reset.
  retryFailedSync: () => invoke("retry_failed_sync"),
  // Setup code for another computer: the saved connection + password + CA + restaurant id as one
  // text, encrypted with the passphrase (>= 8 characters). Administrators only. Resolves to the
  // code string (Settings > Sync, P3-33).
  exportSetupCode: (passphrase) => invoke("export_setup_code", { passphrase }),
};
export const backups = {
  status: () => invoke("backup_status"),
  now: () => invoke("backup_now"),
  setEnabled: (enabled) => invoke("set_backup_enabled", { enabled }),
};

export const archives = {
  list: () => invoke("list_transaction_archives"),
  download: (filename) => invoke("download_transaction_archive", { filename }),
  downloadPdf: (filename) => invoke("download_transaction_archive_pdf", { filename }),
  export: (from, through) => invoke("export_transaction_archive", { from, through }),
};
