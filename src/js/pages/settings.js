/**
 * Settings: restaurant name/currency, password change, the Sync card (components/sync-panel.js,
 * opens after the account password is asked again) and backups. Sync credentials never reach the
 * frontend: the password lives in the OS credential store (P3-05), so the page never shows any
 * stored secret.
 */

import * as api from "../api.js";
import { setSettings, pushToast, withErrorToast } from "../state.js";
import { clearHeaderActions } from "../components/header.js";
import { firstError, isNonEmpty } from "../utils/validation.js";
import { isNotLoggedIn } from "../utils/session.js";
import { escapeHtml } from "../utils/html.js";
import { formatDateTime } from "../utils/dates.js";
import { licenseSummary } from "../utils/license.js";
import { renderSyncPanel, lockSyncPanel } from "../components/sync-panel.js";
import { validatePasswordChange, fieldForBackendError, plainMessage, MIN_NEW_PASSWORD_LENGTH } from "../utils/password.js";

export const title = "Settings";

export async function render(container) {
  clearHeaderActions(document);

  container.innerHTML = `
    <div class="page-heading">
      <div>
        <h1>Settings</h1>
        <p class="page-subtitle">General preferences and optional cloud sync.</p>
      </div>
    </div>
    <div class="card" style="max-width: 32rem;">
      <div class="card-header"><span class="card-title">General</span></div>
      <form id="general-form" novalidate>
        <div class="field">
          <label class="field-label" for="restaurant-name">Company name</label>
          <input class="input" id="restaurant-name" type="text" />
          <span class="field-hint">Shown in the middle of the top bar on every page.</span>
          <span class="field-error" id="restaurant-name-error"></span>
        </div>
        <div class="field">
          <label class="field-label" for="currency">Currency code</label>
          <input class="input input-mono" id="currency" type="text" placeholder="USD" maxlength="3" style="text-transform: uppercase;" />
          <span class="field-hint">3-letter ISO code, e.g. USD, EUR, ETB.</span>
          <span class="field-error" id="currency-error"></span>
        </div>
        <div class="field">
          <label class="field-label" for="restaurant-id">Restaurant ID</label>
          <input class="input input-mono" id="restaurant-id" type="text" readonly />
          <span class="field-hint">Needed to connect another computer to this restaurant (Join existing restaurant).</span>
        </div>
        <div class="form-actions">
          <button class="btn btn-primary" type="submit">Save changes</button>
        </div>
      </form>
    </div>
    <div class="card" style="max-width: 32rem;">
      <div class="card-header"><span class="card-title">Change password</span></div>
      <form id="password-form" novalidate>
        <div class="field">
          <label class="field-label" for="current-password">Current password</label>
          <input class="input" id="current-password" type="password" autocomplete="current-password" />
          <span class="field-error" id="current-password-error"></span>
        </div>
        <div class="field">
          <label class="field-label" for="new-password">New password</label>
          <input class="input" id="new-password" type="password" autocomplete="new-password" />
          <span class="field-hint">At least ${escapeHtml(MIN_NEW_PASSWORD_LENGTH)} characters.</span>
          <span class="field-error" id="new-password-error"></span>
        </div>
        <div class="field">
          <label class="field-label" for="confirm-password">Repeat new password</label>
          <input class="input" id="confirm-password" type="password" autocomplete="new-password" />
          <span class="field-error" id="confirm-password-error"></span>
        </div>
        <div class="form-actions">
          <button class="btn btn-primary" type="submit">Change password</button>
        </div>
      </form>
    </div>
    <div class="card" style="max-width: 32rem;">
      <div class="card-header">
        <span class="card-title">License</span>
        <span class="badge badge-neutral" id="license-badge"></span>
      </div>
      <dl id="license-rows" style="margin: 0 0 var(--space-3) 0;"></dl>
      <p id="license-note" style="font-size: var(--text-sm); color: var(--color-ink-soft); margin: 0;"></p>
    </div>
    <div class="card" style="max-width: 32rem;">
      <div class="card-header">
        <span class="card-title">Sync</span>
        <span class="badge" id="sync-badge"></span>
      </div>
      <p style="font-size: var(--text-sm); color: var(--color-ink-soft); margin-bottom: var(--space-4);">
        The app works fully offline on its local database. Turning on sync shares
        changes with your restaurant's cloud database so other computers can use the same data.
      </p>
      <div id="sync-section"></div>
    </div>
    <div class="card" style="max-width: 32rem;">
      <div class="card-header">
        <span class="card-title">Backups</span>
        <span class="badge" id="backup-badge"></span>
      </div>
      <p style="font-size: var(--text-sm); color: var(--color-ink-soft); margin-bottom: var(--space-4);">
        Once a day the app writes a full Excel (.xlsx) copy of your sales, items,
        expenses, and raw materials to disk — no cloud account needed. The last
        30 days are kept.
      </p>
      <div id="backup-section"></div>
    </div>
  `;

  let settings;
  try {
    settings = await withErrorToast(() => api.settings.get());
  } catch {
    return; // toast already shown
  }

  // The router moves this page's DOM out of `container` into the live outlet
  // once render() resolves, leaving `container` itself empty. Every element a
  // later callback (form submit, sync toggle, backup action) needs must be
  // captured here while `container` still holds it - never re-queried from
  // `container` afterwards.
  const els = {
    nameInput: container.querySelector("#restaurant-name"),
    currencyInput: container.querySelector("#currency"),
    nameError: container.querySelector("#restaurant-name-error"),
    currencyError: container.querySelector("#currency-error"),
    generalForm: container.querySelector("#general-form"),
    passwordForm: container.querySelector("#password-form"),
    syncBadge: container.querySelector("#sync-badge"),
    syncSection: container.querySelector("#sync-section"),
    backupBadge: container.querySelector("#backup-badge"),
    backupSection: container.querySelector("#backup-section"),
    licenseBadge: container.querySelector("#license-badge"),
    licenseRows: container.querySelector("#license-rows"),
    licenseNote: container.querySelector("#license-note"),
  };

  els.nameInput.value = settings.restaurant_name;
  els.currencyInput.value = settings.currency;
  container.querySelector("#restaurant-id").value = settings.restaurant_id || "";

  els.generalForm.addEventListener("submit", async (e) => {
    e.preventDefault();
    els.nameInput.classList.remove("has-error");
    els.currencyInput.classList.remove("has-error");
    els.nameError.textContent = "";
    els.currencyError.textContent = "";

    const restaurantName = els.nameInput.value.trim();
    const currency = els.currencyInput.value.trim().toUpperCase();

    const error = firstError([
      [isNonEmpty(restaurantName), "Enter a company name."],
      [isNonEmpty(currency), "Enter a currency code."],
    ]);
    if (error) {
      const el = error.includes("currency") ? els.currencyInput : els.nameInput;
      const errEl = error.includes("currency") ? els.currencyError : els.nameError;
      el.classList.add("has-error");
      errEl.textContent = error;
      return;
    }

    const submitBtn = e.target.querySelector("button[type=submit]");
    submitBtn.disabled = true;
    try {
      const updated = await withErrorToast(() => api.settings.updateGeneral(restaurantName, currency));
      setSettings(updated);
      pushToast("Settings saved.", "success");
    } catch {
      /* toast already shown */
    } finally {
      submitBtn.disabled = false;
    }
  });

  setupPasswordForm(els.passwordForm);
  lockSyncPanel(); // every visit to this page asks for the account password again
  renderSyncPanel(els, settings);
  renderBackupSection(els);
  renderLicenseCard(els);
}

const LICENSE_BADGE_CLASS = { ok: "badge-sage", warn: "badge-amber", bad: "badge-rust", none: "badge-neutral" };

/**
 * License card (P4-31): read-only. Shows the cached verdict from `activation_status` (no disk read, no key
 * text: the backend never sends the key). Built with DOM calls and textContent only (P5-02 rule).
 */
async function renderLicenseCard(els) {
  let status;
  try {
    status = await api.license.status();
  } catch {
    status = null; // the card then says the status could not be read
  }
  const view = licenseSummary(status, Date.now());
  els.licenseBadge.className = "badge " + (LICENSE_BADGE_CLASS[view.badge.kind] ?? "badge-neutral");
  els.licenseBadge.textContent = view.badge.text;
  els.licenseRows.replaceChildren();
  for (const row of view.rows) {
    const wrap = document.createElement("div");
    wrap.style.cssText = "display: flex; justify-content: space-between; gap: var(--space-3); padding: var(--space-1) 0;";
    const dt = document.createElement("dt");
    dt.style.color = "var(--color-ink-soft)";
    dt.textContent = row.label;
    const dd = document.createElement("dd");
    dd.style.margin = "0";
    if (row.label === "License ID") dd.className = "input-mono";
    dd.textContent = row.value;
    wrap.append(dt, dd);
    els.licenseRows.append(wrap);
  }
  els.licenseNote.textContent = view.note;
  els.licenseNote.hidden = !view.note;
}

/**
 * Change-password form (P1-90). The user is the logged-in one: the backend
 * takes it from the session, so no username or id is sent. Passwords are never
 * trimmed or logged. The form lives in `passwordForm`, which was captured while
 * the container still held it (see the note in render()), so the field lookups
 * below are scoped to the form itself.
 */
function setupPasswordForm(form) {
  const fields = {
    current: { input: form.querySelector("#current-password"), error: form.querySelector("#current-password-error") },
    new: { input: form.querySelector("#new-password"), error: form.querySelector("#new-password-error") },
    confirm: { input: form.querySelector("#confirm-password"), error: form.querySelector("#confirm-password-error") },
  };

  const clearErrors = () => {
    for (const f of Object.values(fields)) {
      f.input.classList.remove("has-error");
      f.error.textContent = "";
    }
  };
  const showError = (name, message) => {
    fields[name].input.classList.add("has-error");
    fields[name].error.textContent = message;
    fields[name].input.focus();
  };
  const clearValues = () => {
    for (const f of Object.values(fields)) f.input.value = "";
  };

  form.addEventListener("submit", async (e) => {
    e.preventDefault();
    clearErrors();

    const current = fields.current.input.value;
    const next = fields.new.input.value;
    const confirm = fields.confirm.input.value;

    const problem = validatePasswordChange(current, next, confirm);
    if (problem) {
      showError(problem.field, problem.message);
      return;
    }

    const submitBtn = form.querySelector("button[type=submit]");
    submitBtn.disabled = true;
    try {
      await api.auth.changePassword(current, next);
      clearValues();
      pushToast("Password changed.", "success");
    } catch (err) {
      // Wrong current password / backend length rule: next to the field.
      // Anything else (lockout, deactivated, not logged in): a toast.
      const field = fieldForBackendError(err);
      if (field) {
        showError(field, plainMessage(err));
        if (field === "current") fields.current.input.value = "";
      } else if (!isNotLoggedIn(err)) {
        pushToast(typeof err === "string" ? err : "Something went wrong.", "error");
      }
    } finally {
      submitBtn.disabled = false;
    }
  });
}

async function renderBackupSection(els) {
  const badge = els.backupBadge;
  const section = els.backupSection;

  let status;
  try {
    status = await withErrorToast(() => api.backups.status());
  } catch {
    return; // toast already shown
  }

  paintBackupSection(badge, section, status);
}

function paintBackupSection(badge, section, status) {
  badge.className = "badge " + (status.enabled ? "badge-sage" : "badge-neutral");
  badge.textContent = status.enabled ? "Enabled" : "Disabled";

  const lastRun = status.last_backup_at
    ? `Last backup: ${formatDateTime(status.last_backup_at)}`
    : "No backup has run yet.";
  section.innerHTML = `
    <p style="font-size: var(--text-sm); margin-bottom: var(--space-1);">${escapeHtml(lastRun)}</p>
    <p style="font-size: var(--text-xs); color: var(--color-ink-soft); margin-bottom: var(--space-4);">
      Saved to: <span class="input-mono">${escapeHtml(status.backup_dir)}</span>
    </p>
    ${status.last_backup_error ? `<p class="field-error" style="margin-top: var(--space-2);">Last attempt failed: ${escapeHtml(status.last_backup_error)}</p>` : ""}
    <div class="form-actions" style="gap: var(--space-2);">
      <button class="btn btn-primary" id="backup-now-btn">Backup now</button>
      <button class="btn ${status.enabled ? "btn-danger" : "btn-secondary"}" id="toggle-backup-btn">
        ${status.enabled ? "Disable backups" : "Enable backups"}
      </button>
    </div>
  `;

  section.querySelector("#backup-now-btn").addEventListener("click", async (e) => {
    e.target.disabled = true;
    try {
      const report = await withErrorToast(() => api.backups.now());
      if (report.error) {
        pushToast(`Backup failed: ${report.error}`, "error");
      } else if (report.ran) {
        pushToast("Backup complete.", "success");
      } else {
        pushToast("Backups are disabled.", "error");
      }
      const refreshed = await api.backups.status();
      paintBackupSection(badge, section, refreshed);
    } catch {
      /* toast already shown */
    } finally {
      e.target.disabled = false;
    }
  });

  section.querySelector("#toggle-backup-btn").addEventListener("click", async (e) => {
    e.target.disabled = true;
    try {
      await withErrorToast(() => api.backups.setEnabled(!status.enabled));
      pushToast(status.enabled ? "Backups disabled." : "Backups enabled.", "success");
      const refreshed = await api.backups.status();
      paintBackupSection(badge, section, refreshed);
    } catch {
      e.target.disabled = false;
    }
  });
}
