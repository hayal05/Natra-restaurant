import * as api from "../api.js";
import { pushToast } from "../state.js";
import { lockMessage, activateErrorMessage, keyLooksPasted } from "../utils/license.js";
import { readKeyFile } from "../utils/key-file.js";
import { buildRequestText, requestFieldError, pastedIdsError, requestInvalidSentence, MAX_RESTAURANT_CHARS, MAX_CONTACT_CHARS } from "../utils/license-request.js";
import { onlineErrorMessage, checkOutcome } from "../utils/license-online.js";
import { createApprovalPoller, DEFAULT_INTERVAL_MS } from "../utils/approval-poll.js";

export const title = "Activate";

// P4-16: the screen shown BEFORE setup and login while this computer has no valid license. Built with DOM
// calls only (no HTML strings), so nothing here adds to the innerHTML audit. The machine code and its Copy
// button (P4-17), the paste-key field (P4-18), key-file import (P4-19), the request actions (P4-20) and the
// request/approval flow (P4-22..P4-29) are added to the `#activation-body` area below.
//
// `render` reads the cached verdict. Active -> straight on to setup/login. No key -> the plain screen.
// Locked -> the same screen with the reason in one sentence.

function el(tag, className, text) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text !== undefined) node.textContent = text;
  return node;
}

// Small stroke icons, built with DOM calls (no HTML strings). Each entry is a list of SVG path/shape specs.
const ICONS = {
  laptop: [["rect", { x: 4, y: 5, width: 16, height: 11, rx: 1.5 }], ["path", { d: "M2 20h20" }]],
  key: [["path", { d: "m21 2-2 2m-7.61 7.61a5.5 5.5 0 1 1-7.778 7.778 5.5 5.5 0 0 1 7.777-7.777zm0 0L15.5 7.5m0 0 3 3L22 7l-3-3m-3.5 3.5L19 4" }]],
  copy: [["rect", { x: 9, y: 9, width: 13, height: 13, rx: 2 }], ["path", { d: "M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1" }]],
  check: [["circle", { cx: 12, cy: 12, r: 10 }], ["path", { d: "m9 12 2 2 4-4" }]],
  folder: [["path", { d: "M20 20a2 2 0 0 0 2-2V8a2 2 0 0 0-2-2h-7.9a2 2 0 0 1-1.69-.9L9.6 3.9A2 2 0 0 0 7.93 3H4a2 2 0 0 0-2 2v13a2 2 0 0 0 2 2Z" }]],
  back: [["path", { d: "M19 12H5" }], ["path", { d: "m12 19-7-7 7-7" }]],
  info: [["circle", { cx: 12, cy: 12, r: 10 }], ["path", { d: "M12 16v-4M12 8h.01" }]],
  user: [["path", { d: "M19 21v-2a4 4 0 0 0-4-4H9a4 4 0 0 0-4 4v2" }], ["circle", { cx: 12, cy: 7, r: 4 }]],
  phone: [["path", { d: "M22 16.92v3a2 2 0 0 1-2.18 2 19.79 19.79 0 0 1-8.63-3.07 19.5 19.5 0 0 1-6-6 19.79 19.79 0 0 1-3.07-8.67A2 2 0 0 1 4.11 2h3a2 2 0 0 1 2 1.72c.127.96.361 1.903.7 2.81a2 2 0 0 1-.45 2.11L8.09 9.91a16 16 0 0 0 6 6l1.27-1.27a2 2 0 0 1 2.11-.45c.907.339 1.85.573 2.81.7A2 2 0 0 1 22 16.92z" }]],
  send: [["path", { d: "m22 2-7 20-4-9-9-4Z" }], ["path", { d: "M22 2 11 13" }]],
  download: [["path", { d: "M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4" }], ["path", { d: "m7 10 5 5 5-5" }], ["path", { d: "M12 15V3" }]],
  clock: [["circle", { cx: 12, cy: 12, r: 10 }], ["path", { d: "M12 6v6l4 2" }]],
};

function icon(name, size) {
  const NS = "http://www.w3.org/2000/svg";
  const svg = document.createElementNS(NS, "svg");
  svg.setAttribute("viewBox", "0 0 24 24");
  svg.setAttribute("fill", "none");
  svg.setAttribute("stroke", "currentColor");
  svg.setAttribute("stroke-width", "2");
  svg.setAttribute("stroke-linecap", "round");
  svg.setAttribute("stroke-linejoin", "round");
  svg.setAttribute("aria-hidden", "true");
  svg.setAttribute("class", "activation-icon");
  if (size) {
    svg.setAttribute("width", size);
    svg.setAttribute("height", size);
  }
  for (const [tag, attrs] of ICONS[name]) {
    const shape = document.createElementNS(NS, tag);
    for (const [k, v] of Object.entries(attrs)) shape.setAttribute(k, String(v));
    svg.append(shape);
  }
  return svg;
}

// A button with an icon and a label. Change the text with setLabel() so the icon stays.
function iconButton(className, iconName, text) {
  const btn = el("button", className);
  const label = el("span", "activation-btn-label", text);
  btn.append(icon(iconName), label);
  btn._label = label;
  return btn;
}
function setLabel(btn, text) {
  (btn._label || btn).textContent = text;
}

// A round navy badge holding an icon (the key, the info mark, the clock).
function badge(iconName, extra) {
  const b = el("span", "activation-badge" + (extra ? " " + extra : ""));
  b.append(icon(iconName));
  return b;
}

// A field label with a small icon before the text.
function iconLabel(id, text, iconName) {
  const label = el("label", "field-label activation-label");
  label.setAttribute("for", id);
  label.append(icon(iconName), el("span", "", text));
  return label;
}

// P4-17: this computer's machine code, read-only, with a Copy button. The code is what the person sends to get
// a key; a key only works on the computer whose code it was issued for.
async function addMachineCode(body) {
  const field = el("div", "field");
  const label = el("label", "field-label", "This computer's code");
  label.setAttribute("for", "machine-code");
  const row = el("div", "activation-code-row");
  const input = el("input", "input");
  input.id = "machine-code";
  input.type = "text";
  input.readOnly = true;
  input.spellcheck = false;
  input.style.fontFamily = "var(--font-mono)";
  input.style.letterSpacing = ".04em";
  const copy = iconButton("btn btn-ghost", "copy", "Copy");
  copy.type = "button";
  copy.disabled = true;
  row.append(input, copy);
  const hint = el("span", "field-error", "");
  hint.style.display = "block";
  hint.style.color = "var(--color-ink-soft)";
  field.append(label, row, hint);
  body.append(field);

  try {
    input.value = await api.license.machineCode();
    hint.textContent = "Send this code when you ask for a license key.";
    copy.disabled = false;
  } catch (err) {
    input.value = "";
    input.placeholder = "Unavailable";
    hint.style.color = "";
    hint.textContent = typeof err === "string" ? err : "Couldn't read this computer's code.";
  }

  copy.addEventListener("click", async () => {
    const ok = await copyText(input.value, input);
    pushToast(ok ? "Code copied." : "Couldn't copy. Select the code and press Ctrl+C.", ok ? "success" : "error");
  });
}

// P4-18: paste the key and press Activate. The backend verifies EVERYTHING (signature, this computer, expiry,
// clock) and saves only a good key; the screen just shows the outcome. A refused key changes nothing.
// `setKeyText(text)` fills the same field (used by the key-file import below).
function addKeyForm(body, onActivated, notice) {
  const form = el("form", "");
  form.noValidate = true;
  const field = el("div", "field");
  const label = el("label", "field-label", "License key");
  label.setAttribute("for", "license-key");
  const area = el("textarea", "input");
  area.id = "license-key";
  area.rows = 3;
  area.spellcheck = false;
  area.autocomplete = "off";
  area.placeholder = "Paste your license key here";
  area.style.fontFamily = "var(--font-mono)";
  area.style.resize = "vertical";
  const error = el("span", "field-error", "");
  error.id = "license-key-error";
  field.append(label, area, error);
  const submit = iconButton("btn btn-primary", "check", "Activate");
  submit.type = "submit";
  // P4-19: import the key from a file. The text only fills the field above; the person still presses
  // Activate, and the backend verifies it exactly like a pasted key.
  const picker = el("input", "");
  picker.type = "file";
  picker.accept = ".txt,.key,.lic,.license,text/plain";
  picker.hidden = true;
  const importBtn = iconButton("btn btn-ghost", "folder", "Import key file…");
  importBtn.type = "button";
  importBtn.addEventListener("click", () => picker.click());
  picker.addEventListener("change", async () => {
    const file = picker.files && picker.files[0];
    picker.value = ""; // choosing the same file again must fire `change` again
    if (!file) return;
    try {
      fillKey(await readKeyFile(file));
    } catch (err) {
      area.classList.add("has-error");
      error.textContent = err && err.message ? err.message : "Couldn't read that file.";
    }
  });
  const actions = el("div", "activation-actions");
  actions.append(submit, importBtn);
  form.append(field, actions, picker);
  body.append(form);

  function fillKey(text) {
    area.value = text;
    error.textContent = "";
    area.classList.remove("has-error");
    area.focus();
  }

  form.addEventListener("submit", async (e) => {
    e.preventDefault();
    error.textContent = "";
    area.classList.remove("has-error");
    if (!keyLooksPasted(area.value)) {
      area.classList.add("has-error");
      error.textContent = "Paste your license key first.";
      return;
    }
    submit.disabled = true;
    setLabel(submit, "Checking…");
    try {
      const status = await api.license.activate(area.value);
      notice.textContent = "";
      pushToast(status && status.customer ? `Activated for ${status.customer}.` : "License activated.", "success");
      await onActivated();
    } catch (err) {
      area.classList.add("has-error");
      error.textContent = activateErrorMessage(err);
      submit.disabled = false;
      setLabel(submit, "Activate");
    }
  });

  return { setKeyText: fillKey };
}

// P4-20 + P4-27: the person types the restaurant name and a contact, then either sends the request from here
// ("Send request online", P4-22 backend) or, for a computer that cannot reach the website, copies the request
// text / saves it as a file in Downloads and sends it from another device. The text is built by
// utils/license-request.js; failures are worded by utils/license-online.js. `shared.showWaiting` (set by the
// request-status section) shows the stored request after it was sent.
function addRequestSection(body, shared) {
  const section = el("div", "activation-section");
  const info = el("div", "activation-info");
  const infoText = el("div", "");
  infoText.append(
    el("h2", "activation-info-title", "Don't have a key yet?"),
    el("p", "activation-info-text", "Enter your details, then send the request from here. Without internet, copy the request or save it as a file and send it to us from another device."),
  );
  info.append(badge("info"), infoText);
  section.append(info);

  const makeField = (id, labelText, max, placeholder, iconName) => {
    const field = el("div", "field");
    const label = iconLabel(id, labelText, iconName);
    const input = el("input", "input");
    input.id = id;
    input.type = "text";
    input.maxLength = max;
    input.autocomplete = "off";
    input.placeholder = placeholder;
    field.append(label, input);
    return { field, input };
  };
  const restaurant = makeField("request-restaurant", "Restaurant name", MAX_RESTAURANT_CHARS, "Your restaurant's name", "user");
  const contact = makeField("request-contact", "Phone or email", MAX_CONTACT_CHARS, "How we can reach you", "phone");
  const error = el("span", "field-error", "");
  error.id = "request-error";
  error.style.display = "block";
  const online = iconButton("btn btn-primary", "send", "Send request online");
  online.type = "button";
  const copy = iconButton("btn btn-ghost", "copy", "Copy request");
  copy.type = "button";
  const save = iconButton("btn btn-ghost", "download", "Save request file");
  save.type = "button";
  const fieldRow = el("div", "activation-row");
  fieldRow.append(restaurant.field, contact.field);
  const requestActions = el("div", "activation-actions");
  requestActions.append(online, copy, save);
  section.append(fieldRow, error, requestActions);
  body.append(section);

  // Builds the text from the typed fields and THIS computer's code; shows the problem under the fields.
  const build = async () => {
    error.textContent = "";
    restaurant.input.classList.remove("has-error");
    contact.input.classList.remove("has-error");
    try {
      return buildRequestText({
        machineCode: await api.license.machineCode(),
        restaurant: restaurant.input.value,
        contact: contact.input.value,
      });
    } catch (err) {
      const message = err && err.message ? err.message : typeof err === "string" ? err : "Couldn't make the request.";
      error.textContent = message;
      if (/restaurant/i.test(message)) restaurant.input.classList.add("has-error");
      else if (/phone|contact/i.test(message)) contact.input.classList.add("has-error");
      return null;
    }
  };

  online.addEventListener("click", async () => {
    error.textContent = "";
    restaurant.input.classList.remove("has-error");
    contact.input.classList.remove("has-error");
    const problem = requestFieldError({ restaurant: restaurant.input.value, contact: contact.input.value });
    if (problem) {
      error.textContent = problem;
      if (/restaurant/i.test(problem)) restaurant.input.classList.add("has-error");
      else contact.input.classList.add("has-error");
      return;
    }
    online.disabled = true;
    setLabel(online, "Sending…");
    try {
      const sent = await api.license.requestOnline(restaurant.input.value, contact.input.value);
      shared.showWaiting(sent);
      pushToast("Request sent. Use Check approval to see when it is approved.", "success");
    } catch (err) {
      error.textContent = onlineErrorMessage(err);
    } finally {
      online.disabled = false;
      setLabel(online, "Send request online");
    }
  });

  copy.addEventListener("click", async () => {
    const text = await build();
    if (text === null) return;
    const ok = await copyText(text);
    pushToast(ok ? "Request copied. Send it to us." : "Couldn't copy. Use Save request file instead.", ok ? "success" : "error");
  });

  save.addEventListener("click", async () => {
    const text = await build();
    if (text === null) return;
    save.disabled = true;
    try {
      const saved = await api.license.saveRequest(text);
      pushToast(`Saved ${saved.filename} in your Downloads folder.`, "success");
    } catch (err) {
      pushToast(typeof err === "string" ? err : "Couldn't save the request file.", "error");
    } finally {
      save.disabled = false;
    }
  });
}

// P4-23 + P4-27: "Your request". Shows the request waiting on this computer and the Check approval button; the
// request can also have been made on the website, which showed a request id and a status token: pasting both
// here lets this computer ask for the approval. The token is stored by the backend and never shown again.
// Check approval asks the website; when it approves, the BACKEND verifies the key and saves it (P4-25), and the
// screen only reports the outcome (utils/license-online.js `checkOutcome`) and moves on when `activated`.
async function addLinkSection(body, shared, onActivated) {
  const section = el("div", "activation-section");
  const box = el("div", "activation-info activation-request");
  const boxText = el("div", "activation-request-text");
  boxText.append(el("h2", "activation-info-title", "Your request"));
  const waiting = el("p", "activation-info-text", "");
  waiting.id = "request-waiting";
  boxText.append(waiting);
  const checkBtn = el("button", "btn btn-ghost activation-check", "Check approval");
  checkBtn.type = "button";
  checkBtn.id = "check-approval";
  const status = el("p", "field-error", "");
  status.id = "approval-status";
  status.setAttribute("role", "status");
  status.style.display = "block";
  // P4-28: optional. Off by default; while it is on and the screen is open, the same check runs by itself every
  // few minutes (never faster than a minute, slower after failures, stops on any final answer).
  const autoRow = el("label", "");
  autoRow.style.display = "flex";
  autoRow.style.gap = ".5rem";
  autoRow.style.alignItems = "center";
  autoRow.style.margin = ".5rem 0 .25rem";
  autoRow.style.fontSize = ".78rem";
  const auto = el("input", "");
  auto.type = "checkbox";
  auto.id = "auto-check-approval";
  autoRow.append(auto, el("span", "", `Check automatically every ${Math.round(DEFAULT_INTERVAL_MS / 60000)} minutes while this screen is open`));
  box.append(badge("clock"), boxText, checkBtn);
  section.append(box, autoRow, status);

  // Folded away by default so the whole screen fits without scrolling; open it only for a request made on the website.
  const more = el("details", "activation-more");
  more.append(el("summary", "", "Requested on the website instead?"));
  const hint = el("p", "auth-card-subheading", "Paste the request ID and status token shown there.");
  more.append(hint);

  const makeField = (id, labelText, placeholder) => {
    const field = el("div", "field");
    const label = el("label", "field-label", labelText);
    label.setAttribute("for", id);
    const input = el("input", "input");
    input.id = id;
    input.type = "text";
    input.autocomplete = "off";
    input.spellcheck = false;
    input.maxLength = 256;
    input.placeholder = placeholder;
    input.style.fontFamily = "var(--font-mono)";
    field.append(label, input);
    return { field, input };
  };
  const idField = makeField("link-request-id", "Request ID", "Paste the request ID");
  const tokenField = makeField("link-status-token", "Status token", "Paste the status token");
  const error = el("span", "field-error", "");
  error.id = "link-error";
  error.style.display = "block";
  const save = el("button", "btn btn-ghost", "Save request details");
  save.type = "button";
  const linkRow = el("div", "activation-row");
  linkRow.append(idField.field, tokenField.field);
  const saveRow = el("div", "activation-actions");
  saveRow.append(save);
  more.append(linkRow, error, saveRow);
  section.append(more);
  body.append(section);

  const setStatus = (text, isProblem) => {
    status.textContent = text;
    status.style.color = isProblem ? "" : "var(--color-ink-soft)";
  };

  const showWaiting = (pending) => {
    waiting.textContent = pending
      ? `A request is waiting for approval (ID ${pending.request_id}).`
      : "No request is waiting on this computer.";
    setStatus("", false);
  };
  shared.showWaiting = showWaiting;
  try {
    showWaiting(await api.license.pendingRequest());
  } catch (_err) {
    showWaiting(null);
  }

  // One check = what both the button and the automatic check do. Resolves {result} | {error} | {skipped}.
  let busy = false;
  let poller = null;
  async function runCheck() {
    if (busy) return { skipped: true };
    busy = true;
    checkBtn.disabled = true;
    setLabel(checkBtn, "Checking…");
    setStatus("", false);
    try {
      const result = await api.license.checkRequest();
      const outcome = checkOutcome(result);
      setStatus(outcome.message, outcome.kind === "key_refused" || outcome.kind === "rejected" || outcome.kind === "unknown");
      if (outcome.kind === "activated") {
        if (poller) poller.stop("activated");
        pushToast(outcome.message, "success");
        await onActivated();
      }
      return { result };
    } catch (err) {
      setStatus(onlineErrorMessage(err), true);
      return { error: err };
    } finally {
      busy = false;
      checkBtn.disabled = false;
      setLabel(checkBtn, "Check approval");
    }
  }

  poller = createApprovalPoller({
    check: runCheck,
    shouldRun: () => section.isConnected,
    intervalMs: DEFAULT_INTERVAL_MS,
    log: (line) => console.debug(`[license] auto-check: ${line}`),
    onStop: () => {
      auto.checked = false;
    },
  });
  auto.addEventListener("change", () => {
    if (auto.checked) poller.start();
    else poller.stop("turned off");
  });

  checkBtn.addEventListener("click", () => {
    runCheck();
  });

  save.addEventListener("click", async () => {
    error.textContent = "";
    idField.input.classList.remove("has-error");
    tokenField.input.classList.remove("has-error");
    const problem = pastedIdsError(idField.input.value, tokenField.input.value);
    if (problem) {
      error.textContent = problem;
      (/token/i.test(problem) ? tokenField : idField).input.classList.add("has-error");
      return;
    }
    save.disabled = true;
    try {
      const sent = await api.license.linkRequest(idField.input.value, tokenField.input.value);
      idField.input.value = "";
      tokenField.input.value = "";
      showWaiting(sent);
      pushToast("Request details saved.", "success");
    } catch (err) {
      error.textContent = requestInvalidSentence(err) || (typeof err === "string" ? err : "Couldn't save the request details.");
    } finally {
      save.disabled = false;
    }
  });
}

// Clipboard API first; falls back to selecting the field and execCommand (older webviews).
async function copyText(text, input) {
  if (!text) return false;
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch (_err) {
    try {
      let target = input;
      let temp = null;
      if (!target) {
        // No field to select (the request text): use a throw-away one.
        temp = document.createElement("textarea");
        temp.value = text;
        temp.style.position = "fixed";
        temp.style.opacity = "0";
        document.body.appendChild(temp);
        target = temp;
      }
      target.focus();
      target.select();
      const ok = document.execCommand("copy");
      if (temp) temp.remove();
      return ok;
    } catch (_err2) {
      return false;
    }
  }
}

export async function render(container) {
  const { continueAfterLicense } = await import("../app.js");

  let status;
  try {
    status = await api.license.status();
  } catch (err) {
    status = null;
    pushToast(typeof err === "string" ? err : "Couldn't read the license status.", "error", 0);
  }
  if (status && status.status === "active") {
    // Nothing to do here; leave on the next frame so this render finishes first.
    queueMicrotask(() => continueAfterLicense());
    return;
  }

  const card = el("div", "auth-card activation-card glass glass-card");

  // Header: the wordmark on the left, the license state on the right.
  const header = el("div", "activation-header");
  header.append(el("div", "activation-header-name", "NATRA"), el("span", "activation-chip", status && status.status === "locked" ? "Locked" : "Not activated"));
  card.append(header);

  // Two panels so the whole screen fits the window with no scrolling: "I have a key" on the left,
  // "ask for a key" on the right (they stack into one column only on a narrow window).
  const body = el("div", "activation-grid");
  body.id = "activation-body";
  const left = el("div", "activation-col activation-panel");
  const right = el("div", "activation-col activation-panel");
  left.dataset.view = "key";
  right.dataset.view = "request";
  body.append(left, right);
  card.append(body);

  const head = el("div", "activation-panel-head");
  const headText = el("div", "");
  headText.append(
    el("h1", "auth-card-heading", "Activate NATRA"),
    el("p", "auth-card-subheading", "NATRA needs a license key for this computer before it can be used."),
  );
  head.append(headText);
  left.append(head);

  const notice = el("p", "field-error", "");
  notice.id = "activation-notice";
  notice.setAttribute("role", "status");
  notice.style.display = "block";
  if (status && status.status === "locked") notice.textContent = lockMessage(status.lock_code ?? "");
  left.append(notice);

  await addMachineCode(left);
  const keyForm = addKeyForm(left, continueAfterLicense, notice);
  const shared = { showWaiting: () => {} };
  // The request flow is its own view inside the same card; "Request one online" opens it, "Back" returns.
  const backRow = el("div", "activation-backrow");
  const backLink = iconButton("activation-link", "back", "Back to license key");
  backLink.type = "button";
  backLink.addEventListener("click", () => card.classList.remove("is-requesting"));
  backRow.append(backLink);
  right.append(backRow);
  addRequestSection(right, shared);
  await addLinkSection(right, shared, continueAfterLicense);
  // A request already waiting for approval: open straight on it.
  try {
    if (await api.license.pendingRequest()) card.classList.add("is-requesting");
  } catch (_err) { /* stay on the key view */ }

  const recheck = iconButton("btn btn-ghost activation-recheck", "back", "Check again");
  recheck.type = "button";
  recheck.addEventListener("click", async () => {
    recheck.disabled = true;
    try {
      const now = await api.license.status();
      if (now.status === "active") {
        await continueAfterLicense();
        return;
      }
      notice.textContent = now.status === "locked" ? lockMessage(now.lock_code ?? "") : "";
    } catch (err) {
      pushToast(typeof err === "string" ? err : "Couldn't read the license status.", "error");
    } finally {
      recheck.disabled = false;
    }
  });
  const footer = el("div", "activation-footer");
  const ask = el("div", "activation-ask");
  const askLink = el("button", "activation-link", "Request one online \u2192");
  askLink.type = "button";
  askLink.addEventListener("click", () => card.classList.add("is-requesting"));
  ask.append(el("span", "", "Don't have a key yet?"), askLink);
  footer.append(ask, recheck);
  left.append(footer);

  container.append(card);
}
