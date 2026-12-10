/**
 * Settings > Sync (P3-33). The whole card body:
 *   1. locked: the account password is asked again (`confirm_password`) before anything shows;
 *   2. unlocked: connection fields (Test / Save / Clear), the database certificate, the
 *      on/off switch (turning on re-tests the SAVED connection first), and the setup code for
 *      another computer.
 *
 * No secret is ever written into the page: the stored password and certificate stay in the
 * backend, typed values are cleared after use, and every dynamic text goes in with
 * `textContent` (templates below are static, see docs/INNERHTML_AUDIT.md).
 */

import * as api from "../api.js";
import { setSettings, pushToast, withErrorToast } from "../state.js";
import { SYNC_CHANGED_EVENT } from "./sync-indicator.js";
import { summarizeSync, syncNowOutcome, POLL_MS } from "../utils/sync-status.js";
import { isNotLoggedIn } from "../utils/session.js";
import { readCaFile, caStateText, importedText } from "../utils/ca-file.js";
import {
  validateConnection, connectionArgs, describeTestReport, errorText, validateExportPassphrase,
} from "../utils/sync-form.js";

const DEFAULT_PORT = "5432";

// Unlocked only while this visit to the Settings page lasts (settings.js calls lockSyncPanel()
// every time the page is drawn), so leaving the page locks it again.
let unlocked = false;
export function lockSyncPanel() {
  unlocked = false;
}

function make(tag, text, className) {
  const node = document.createElement(tag);
  if (text !== undefined) node.textContent = text;
  if (className) node.className = className;
  return node;
}

/** Tell the header indicator the switch changed, so it updates now instead of in a few seconds. */
function announceChange() {
  window.dispatchEvent(new Event(SYNC_CHANGED_EVENT));
}

function paintBadge(badge, enabled) {
  badge.className = "badge " + (enabled ? "badge-sage" : "badge-neutral");
  badge.textContent = enabled ? "Enabled" : "Disabled";
}

/**
 * Draw the Sync card body into `els.syncSection` and keep `els.syncBadge` in step.
 * @param {{syncSection: HTMLElement, syncBadge: HTMLElement}} els
 * @param {{sync_enabled: boolean}} settings
 */
export function renderSyncPanel(els, settings) {
  // The card body is two parts: the status block (last sync, counts; always visible while sync
  // is on) and the body (locked form or the unlocked controls). `root` stays the original
  // element when the paint functions call back in with their own `els`.
  const root = els.root ?? els.syncSection;
  let body = root.querySelector(":scope > #sync-body");
  let statusHost = root.querySelector(":scope > #sync-status-block");
  if (!body || !statusHost) {
    root.innerHTML = `<div id="sync-status-block"></div><div id="sync-body"></div>`;
    body = root.querySelector(":scope > #sync-body");
    statusHost = root.querySelector(":scope > #sync-status-block");
    mountStatusBlock(statusHost);
  }
  statusHost.hidden = !settings.sync_enabled;
  statusHost.dispatchEvent(new Event("natra-status-refresh"));

  const inner = { ...els, root, syncSection: body };
  paintBadge(els.syncBadge, settings.sync_enabled);
  if (unlocked) {
    paintUnlocked(inner, settings);
  } else {
    paintLocked(inner, settings);
  }
}

// ---------------------------------------------------------------- status block (P3-35)

/**
 * "Last sync: 2 minutes ago. / 3 changes waiting to be sent. / 1 change could not be synced
 * [Try again]" plus the reasons for failures in plain sentences. Not secret, so it shows while the
 * settings are locked. Refreshes every few seconds while the page is on screen (the timer ends
 * itself when the block leaves the document) and on `natra-status-refresh`.
 */
function mountStatusBlock(host) {
  host.style.cssText = "margin-bottom: var(--space-4);";
  host.innerHTML = `
    <p id="st-last" style="font-size: var(--text-sm); margin-bottom: var(--space-1);"></p>
    <p id="st-error" class="field-error" hidden></p>
    <p id="st-pending" style="font-size: var(--text-sm); margin-bottom: var(--space-1);"></p>
    <p id="st-storage" hidden style="font-size: var(--text-sm); margin-bottom: var(--space-1);"></p>
    <button type="button" class="btn btn-secondary btn-sm" id="st-sync-now" style="margin-bottom: var(--space-2);">Sync now</button>
    <div id="st-failed-wrap" hidden>
      <p id="st-failed" class="field-error"></p>
      <ul id="st-problems" style="margin: var(--space-1) 0 var(--space-2) var(--space-4); font-size: var(--text-sm);"></ul>
      <button type="button" class="btn btn-secondary btn-sm" id="st-retry">Try again</button>
    </div>
  `;
  const q = (sel) => host.querySelector(sel);
  const lastEl = q("#st-last");
  const errorEl = q("#st-error");
  const pendingEl = q("#st-pending");
  const storageEl = q("#st-storage");
  const failedWrap = q("#st-failed-wrap");
  const failedEl = q("#st-failed");
  const problemsEl = q("#st-problems");
  const retryBtn = q("#st-retry");
  const syncNowBtn = q("#st-sync-now");
  let inFlight = false;
  let timer = null;

  const refresh = async () => {
    if (host.hidden || inFlight) return;
    inFlight = true;
    try {
      const [status, counts] = await Promise.all([api.settings.syncStatus(), api.settings.syncQueueStatus()]);
      const sum = summarizeSync(status, counts, Date.now());
      lastEl.textContent = sum.lastLine;
      lastEl.title = sum.lastAtUnix ? new Date(sum.lastAtUnix * 1000).toLocaleString() : "";
      errorEl.hidden = sum.errorLine === null;
      errorEl.textContent = sum.errorLine ?? "";
      errorEl.title = sum.errorTechnical ?? ""; // the technical words, for a support request
      pendingEl.textContent = sum.pendingLine;
      // Cloud storage (P5-11): only from 70 % full; amber as a warning, red when almost full.
      storageEl.hidden = sum.storageLine === null;
      storageEl.textContent = sum.storageLine ?? "";
      storageEl.style.color = sum.storageLevel === "critical" ? "var(--color-rust-dark)" : "var(--color-amber-dark)";
      storageEl.title = status && status.storage ? `Checked ${new Date(status.storage.checked_at_unix * 1000).toLocaleString()}` : "";
      failedWrap.hidden = sum.failedLine === null;
      if (sum.failedLine !== null) {
        failedEl.textContent = sum.failedLine;
        const problems = await api.settings.syncProblems();
        problemsEl.replaceChildren();
        for (const p of problems.slice(0, 5)) problemsEl.appendChild(make("li", p.message));
        if (problems.length > 5) problemsEl.appendChild(make("li", `…and ${problems.length - 5} more.`));
      }
    } catch {
      /* keep what is shown; a lost session is handled by api.js */
    } finally {
      inFlight = false;
    }
  };

  retryBtn.addEventListener("click", async () => {
    retryBtn.disabled = true;
    try {
      const n = await withErrorToast(() => api.settings.retryFailedSync());
      pushToast(n === 1 ? "1 change will be tried again." : `${n} changes will be tried again.`, "success");
      announceChange();
    } catch {
      /* toast already shown */
    } finally {
      retryBtn.disabled = false;
      refresh();
    }
  });

  // "Sync now" (P3-37): one cycle right now, then say in a sentence what it did. The backend
  // refuses to overlap with the background loop (`busy`), so pressing it twice is harmless; the
  // button is disabled while the call runs anyway.
  syncNowBtn.addEventListener("click", async () => {
    syncNowBtn.disabled = true;
    syncNowBtn.textContent = "Syncing…";
    try {
      const report = await api.settings.syncNow();
      let kind = null;
      if (report && report.error) {
        try {
          const status = await api.settings.syncStatus();
          kind = status && status.last ? status.last.kind ?? null : null;
        } catch {
          /* the words of the report are enough */
        }
      }
      const outcome = syncNowOutcome(report, kind);
      pushToast(outcome.text, outcome.variant, outcome.variant === "error" ? 8000 : 4000);
    } catch (err) {
      if (!isNotLoggedIn(err)) pushToast(typeof err === "string" ? err : "Sync could not run.", "error");
    } finally {
      syncNowBtn.disabled = false;
      syncNowBtn.textContent = "Sync now";
      announceChange();
      refresh();
    }
  });

  host.addEventListener("natra-status-refresh", refresh);
  window.addEventListener(SYNC_CHANGED_EVENT, refresh);
  timer = setInterval(() => {
    if (!host.isConnected) {
      // The person left the Settings page: stop polling and drop the listener.
      clearInterval(timer);
      window.removeEventListener(SYNC_CHANGED_EVENT, refresh);
      return;
    }
    refresh();
  }, POLL_MS);
}

// ---------------------------------------------------------------- locked

function paintLocked(els, settings) {
  const section = els.syncSection;
  section.innerHTML = `
    <form id="sync-unlock-form" novalidate>
      <div class="field">
        <label class="field-label" for="sync-unlock-password">Your account password</label>
        <input class="input" id="sync-unlock-password" type="password" autocomplete="current-password" />
        <span class="field-hint">Enter it again to see or change the sync settings.</span>
        <span class="field-error" id="sync-unlock-error"></span>
      </div>
      <div class="form-actions">
        <button class="btn btn-primary" type="submit">Unlock sync settings</button>
      </div>
    </form>
  `;
  const form = section.querySelector("#sync-unlock-form");
  const input = section.querySelector("#sync-unlock-password");
  const error = section.querySelector("#sync-unlock-error");
  const button = form.querySelector("button[type=submit]");

  form.addEventListener("submit", async (e) => {
    e.preventDefault();
    error.textContent = "";
    input.classList.remove("has-error");
    const password = input.value; // never trimmed
    if (password === "") {
      input.classList.add("has-error");
      error.textContent = "Enter your password.";
      return;
    }
    button.disabled = true;
    try {
      await api.auth.confirmPassword(password);
      input.value = "";
      unlocked = true;
      renderSyncPanel(els, settings);
    } catch (err) {
      input.value = "";
      if (!isNotLoggedIn(err)) {
        input.classList.add("has-error");
        error.textContent = errorText(err);
        input.focus();
      }
      button.disabled = false;
    }
  });
}

// ---------------------------------------------------------------- unlocked

async function paintUnlocked(els, settings) {
  const section = els.syncSection;
  section.replaceChildren(make("p", "Loading…", "field-hint"));

  let status;
  try {
    status = await withErrorToast(() => api.settings.syncConfigStatus());
  } catch {
    unlocked = false;
    paintLocked(els, settings);
    return;
  }

  // `state` is what the callbacks below share. `settings` is replaced when a command returns
  // the new settings row.
  const state = { settings, status };

  section.innerHTML = `
    <form id="sync-form" novalidate>
      <div class="field">
        <label class="field-label" for="sync-host">Database host</label>
        <input class="input input-mono" id="sync-host" type="text" autocomplete="off" spellcheck="false" />
        <span class="field-error" id="sync-host-error"></span>
      </div>
      <div class="field">
        <label class="field-label" for="sync-port">Port</label>
        <input class="input input-mono" id="sync-port" type="text" inputmode="numeric" autocomplete="off" maxlength="5" />
        <span class="field-error" id="sync-port-error"></span>
      </div>
      <div class="field">
        <label class="field-label" for="sync-dbname">Database name</label>
        <input class="input input-mono" id="sync-dbname" type="text" autocomplete="off" spellcheck="false" />
        <span class="field-error" id="sync-dbname-error"></span>
      </div>
      <div class="field">
        <label class="field-label" for="sync-user">Database user</label>
        <input class="input input-mono" id="sync-user" type="text" autocomplete="off" spellcheck="false" />
        <span class="field-error" id="sync-user-error"></span>
      </div>
      <div class="field">
        <label class="field-label" for="sync-password">Database password</label>
        <input class="input" id="sync-password" type="password" autocomplete="new-password" />
        <span class="field-hint" id="sync-password-hint"></span>
        <span class="field-error" id="sync-password-error"></span>
      </div>
      <p class="field-error" id="sync-store-error"></p>
      <div class="form-actions" style="gap: var(--space-2); flex-wrap: wrap;">
        <button class="btn btn-secondary" type="button" id="sync-test-btn">Test connection</button>
        <button class="btn btn-primary" type="submit" id="sync-save-btn">Save</button>
        <button class="btn btn-ghost" type="button" id="sync-clear-btn">Clear…</button>
      </div>
    </form>
    <div id="sync-clear-confirm" hidden style="margin-top: var(--space-3);">
      <p style="font-size: var(--text-sm);">Forget this connection and its password, and switch sync off? Your data on this computer stays.</p>
      <div class="form-actions" style="gap: var(--space-2);">
        <button class="btn btn-danger btn-sm" type="button" id="sync-clear-yes">Yes, clear it</button>
        <button class="btn btn-secondary btn-sm" type="button" id="sync-clear-no">Cancel</button>
      </div>
    </div>
    <div id="sync-test-result" role="status" style="margin-top: var(--space-3);"></div>
    <div id="ca-block"></div>
    <div id="sync-switch-block" style="margin-top: var(--space-5);"></div>
    <div id="setup-code-block" style="margin-top: var(--space-5);"></div>
    <div class="form-actions" style="margin-top: var(--space-5);">
      <button class="btn btn-ghost btn-sm" type="button" id="sync-lock-btn">Lock sync settings</button>
    </div>
  `;

  const q = (sel) => section.querySelector(sel);
  const fields = {
    host: { input: q("#sync-host"), error: q("#sync-host-error") },
    port: { input: q("#sync-port"), error: q("#sync-port-error") },
    dbname: { input: q("#sync-dbname"), error: q("#sync-dbname-error") },
    user: { input: q("#sync-user"), error: q("#sync-user-error") },
    password: { input: q("#sync-password"), error: q("#sync-password-error") },
  };
  const form = q("#sync-form");
  const testBtn = q("#sync-test-btn");
  const saveBtn = q("#sync-save-btn");
  const clearBtn = q("#sync-clear-btn");
  const clearConfirm = q("#sync-clear-confirm");
  const resultHost = q("#sync-test-result");
  const passwordHint = q("#sync-password-hint");

  const readValues = () => ({
    host: fields.host.input.value,
    port: fields.port.input.value,
    dbname: fields.dbname.input.value,
    user: fields.user.input.value,
    password: fields.password.input.value, // never trimmed
  });
  const clearErrors = () => {
    for (const f of Object.values(fields)) {
      f.input.classList.remove("has-error");
      f.error.textContent = "";
    }
  };
  const validate = () => {
    clearErrors();
    const problem = validateConnection(readValues(), state.status.has_password);
    if (problem) {
      const f = fields[problem.field];
      f.input.classList.add("has-error");
      f.error.textContent = problem.message;
      f.input.focus();
    }
    return problem === null;
  };
  const setBusy = (busy) => {
    testBtn.disabled = busy;
    saveBtn.disabled = busy;
    clearBtn.disabled = busy;
  };

  const fillFromStatus = () => {
    const c = state.status.config;
    fields.host.input.value = c ? c.host : "";
    fields.port.input.value = c ? String(c.port) : DEFAULT_PORT;
    fields.dbname.input.value = c ? c.dbname : "";
    fields.user.input.value = c ? c.user : "";
    fields.password.input.value = "";
    passwordHint.textContent = state.status.has_password
      ? "A password is saved. Leave this empty to keep it."
      : "Not saved yet.";
    q("#sync-store-error").textContent = state.status.credential_store_error
      ? `The system password store has a problem: ${state.status.credential_store_error}`
      : "";
    clearBtn.hidden = !state.status.config;
  };
  fillFromStatus();

  const showResult = (description) => {
    resultHost.replaceChildren();
    const head = make("p", description.headline, description.ok ? "badge badge-sage" : "badge badge-rust");
    resultHost.appendChild(head);
    if (description.details.length > 0) {
      const list = make("ul");
      list.style.cssText = "margin: var(--space-2) 0 0 var(--space-4); font-size: var(--text-sm);";
      for (const line of description.details) list.appendChild(make("li", line));
      resultHost.appendChild(list);
    }
  };
  const showFailure = (err) => {
    resultHost.replaceChildren(make("p", errorText(err, "Could not connect."), "field-error"));
  };

  // Re-read the status (after Save / CA import) and repaint what depends on it.
  const refreshStatus = async () => {
    try {
      state.status = await api.settings.syncConfigStatus();
    } catch {
      return;
    }
    clearBtn.hidden = !state.status.config;
    passwordHint.textContent = state.status.has_password
      ? "A password is saved. Leave this empty to keep it."
      : "Not saved yet.";
    paintSwitch();
    paintSetupCode();
  };

  // ---- Test
  testBtn.addEventListener("click", async () => {
    if (!validate()) return;
    const a = connectionArgs(readValues());
    setBusy(true);
    testBtn.textContent = "Testing…";
    resultHost.replaceChildren();
    try {
      const report = await api.settings.testSyncConnection(a.host, a.port, a.dbname, a.user, a.password);
      showResult(describeTestReport(report));
    } catch (err) {
      if (!isNotLoggedIn(err)) showFailure(err);
    } finally {
      testBtn.textContent = "Test connection";
      setBusy(false);
    }
  });

  // ---- Save
  form.addEventListener("submit", async (e) => {
    e.preventDefault();
    if (!validate()) return;
    const a = connectionArgs(readValues());
    setBusy(true);
    try {
      await withErrorToast(() => api.settings.saveSyncConfig(a.host, a.port, a.dbname, a.user, a.password));
      fields.password.input.value = ""; // the password now lives in the system store only
      pushToast("Connection saved.", "success");
      await refreshStatus();
    } catch {
      /* toast already shown */
    } finally {
      setBusy(false);
    }
  });

  // ---- Clear (two steps, no browser dialog)
  clearBtn.addEventListener("click", () => {
    clearConfirm.hidden = false;
  });
  q("#sync-clear-no").addEventListener("click", () => {
    clearConfirm.hidden = true;
  });
  q("#sync-clear-yes").addEventListener("click", async (e) => {
    e.target.disabled = true;
    try {
      const updated = await withErrorToast(() => api.settings.clearSyncConfig());
      setSettings(updated);
      pushToast("Connection cleared. Sync is off.", "success");
      announceChange();
      renderSyncPanel(els, updated);
    } catch {
      e.target.disabled = false;
    }
  });

  // ---- Lock
  q("#sync-lock-btn").addEventListener("click", () => {
    unlocked = false;
    renderSyncPanel(els, state.settings);
  });

  // ---- Certificate
  renderCaBlock(q("#ca-block"), state, refreshStatus);

  // ---- On / off
  const switchHost = q("#sync-switch-block");
  function paintSwitch() {
    switchHost.replaceChildren();
    const enabled = state.settings.sync_enabled;
    switchHost.appendChild(make("div", enabled ? "Sync is on" : "Sync is off", "field-label"));

    if (enabled) {
      const off = make("button", "Turn sync off", "btn btn-danger");
      off.type = "button";
      off.addEventListener("click", async () => {
        off.disabled = true;
        try {
          const updated = await withErrorToast(() => api.settings.disableSync());
          setSettings(updated);
          state.settings = updated;
          paintBadge(els.syncBadge, updated.sync_enabled);
          pushToast("Sync turned off.", "success");
          announceChange();
          paintSwitch();
        } catch {
          off.disabled = false;
        }
      });
      switchHost.appendChild(off);
      return;
    }

    const ready = state.status.ready;
    switchHost.appendChild(
      make(
        "p",
        ready
          ? "The connection is saved. Turning sync on tests it first."
          : "Save the connection with its password and import the database certificate to turn sync on.",
        "field-hint"
      )
    );
    const on = make("button", "Turn sync on", "btn btn-primary");
    on.type = "button";
    on.disabled = !ready;
    on.addEventListener("click", async () => {
      const c = state.status.config;
      if (!c) return;
      on.disabled = true;
      on.textContent = "Testing…";
      resultHost.replaceChildren();
      try {
        // The SAVED connection is the one that will be used, so that is what gets tested.
        const report = await api.settings.testSyncConnection(c.host, c.port, c.dbname, c.user, null);
        const description = describeTestReport(report);
        showResult(description);
        if (!description.ok) {
          on.textContent = "Turn sync on";
          on.disabled = false;
          return;
        }
        const updated = await withErrorToast(() => api.settings.enableSync());
        setSettings(updated);
        state.settings = updated;
        paintBadge(els.syncBadge, updated.sync_enabled);
        pushToast("Sync is on.", "success");
        announceChange();
        paintSwitch();
      } catch (err) {
        if (!isNotLoggedIn(err)) showFailure(err);
        on.textContent = "Turn sync on";
        on.disabled = !state.status.ready;
      }
    });
    switchHost.appendChild(on);
  }
  paintSwitch();

  // ---- Setup code for another computer
  const codeHost = q("#setup-code-block");
  function paintSetupCode() {
    codeHost.replaceChildren();
    codeHost.innerHTML = `
      <div class="field-label">Set up another computer</div>
      <p class="field-hint" id="code-hint"></p>
      <div class="field">
        <label class="field-label" for="code-pass">Passphrase for the code</label>
        <input class="input" id="code-pass" type="password" autocomplete="new-password" />
      </div>
      <div class="field">
        <label class="field-label" for="code-pass2">Repeat the passphrase</label>
        <input class="input" id="code-pass2" type="password" autocomplete="new-password" />
        <span class="field-error" id="code-error"></span>
      </div>
      <div class="form-actions"><button class="btn btn-secondary" type="button" id="code-make-btn">Create setup code</button></div>
      <div id="code-result" hidden style="margin-top: var(--space-3);">
        <textarea class="textarea input-mono" id="code-text" rows="5" readonly spellcheck="false"></textarea>
        <p class="field-hint">Keep this code and its passphrase private. Together they open your restaurant's cloud database. Send them separately.</p>
        <div class="form-actions" style="gap: var(--space-2);">
          <button class="btn btn-secondary btn-sm" type="button" id="code-copy-btn">Copy code</button>
          <button class="btn btn-ghost btn-sm" type="button" id="code-hide-btn">Hide code</button>
        </div>
      </div>
    `;
    const c = (sel) => codeHost.querySelector(sel);
    c("#code-hint").textContent = state.status.ready
      ? "Make a code that connects another computer to this restaurant (Join existing restaurant, then Use a setup code). Only an administrator can do this."
      : "Save the connection with its password and import the certificate first.";
    const makeBtn = c("#code-make-btn");
    makeBtn.disabled = !state.status.ready;
    const pass = c("#code-pass");
    const pass2 = c("#code-pass2");
    const err = c("#code-error");
    const result = c("#code-result");
    const text = c("#code-text");

    const hideCode = () => {
      text.value = "";
      result.hidden = true;
    };

    makeBtn.addEventListener("click", async () => {
      err.textContent = "";
      hideCode();
      const problem = validateExportPassphrase(pass.value, pass2.value);
      if (problem) {
        err.textContent = problem;
        return;
      }
      makeBtn.disabled = true;
      makeBtn.textContent = "Creating…";
      try {
        text.value = await api.settings.exportSetupCode(pass.value);
        pass.value = "";
        pass2.value = "";
        result.hidden = false;
      } catch (e) {
        if (!isNotLoggedIn(e)) err.textContent = errorText(e);
      } finally {
        makeBtn.textContent = "Create setup code";
        makeBtn.disabled = !state.status.ready;
      }
    });

    c("#code-copy-btn").addEventListener("click", async () => {
      try {
        await navigator.clipboard.writeText(text.value);
        pushToast("Setup code copied.", "success");
      } catch {
        text.focus();
        text.select(); // the clipboard is not available: the person can copy it by hand
        pushToast("Could not copy. The code is selected, press Ctrl+C.", "error");
      }
    });
    c("#code-hide-btn").addEventListener("click", hideCode);
  }
  paintSetupCode();
}

// ---------------------------------------------------------------- certificate

/**
 * "Database certificate": pick the CA file of the cloud database (P3-10). The file is read here
 * and checked/stored by the backend (`import_sync_ca`); its text is never shown.
 * `onChange` runs after an import so the screen can re-check what is ready.
 */
function renderCaBlock(host, state, onChange) {
  host.innerHTML = `
    <div style="margin-top: var(--space-4);">
      <div class="field-label">Database certificate</div>
      <p id="ca-status" class="field-hint"></p>
      <input type="file" id="ca-file" accept=".pem,.crt,.cer,.cert" style="display: none;" />
      <button type="button" class="btn btn-secondary" id="ca-import-btn">Import certificate…</button>
    </div>
  `;
  const statusEl = host.querySelector("#ca-status");
  const fileInput = host.querySelector("#ca-file");
  const button = host.querySelector("#ca-import-btn");

  statusEl.textContent = caStateText(state.status.ca);

  button.addEventListener("click", () => fileInput.click());
  fileInput.addEventListener("change", async () => {
    const file = fileInput.files && fileInput.files[0];
    fileInput.value = ""; // picking the same file again must fire "change" again
    if (!file) return;
    button.disabled = true;
    try {
      const bytes = await readCaFile(file);
      const result = await withErrorToast(() => api.settings.importSyncCa(bytes));
      pushToast(importedText(result), "success");
    } catch (err) {
      // withErrorToast already showed backend errors; local ones (too big, empty) are shown here.
      if (err instanceof Error && !isNotLoggedIn(err)) pushToast(err.message, "error");
    } finally {
      button.disabled = false;
      await onChange();
      statusEl.textContent = caStateText(state.status.ca);
    }
  });
}
