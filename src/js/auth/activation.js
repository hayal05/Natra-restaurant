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

function brand() {
  const row = el("div", "auth-card-brand");
  row.append(el("span", "logo-placeholder", "logo should be here"));
  const name = el("span", "sidebar-brand-name", "NATRA");
  name.style.color = "var(--color-ink)";
  name.style.fontSize = "1.15rem";
  row.append(name);
  return row;
}

// P4-17: this computer's machine code, read-only, with a Copy button. The code is what the person sends to get
// a key; a key only works on the computer whose code it was issued for.
async function addMachineCode(body) {
  const field = el("div", "field");
  const label = el("label", "field-label", "This computer's code");
  label.setAttribute("for", "machine-code");
  const row = el("div", "");
  row.style.display = "flex";
  row.style.gap = ".5rem";
  const input = el("input", "input");
  input.id = "machine-code";
  input.type = "text";
  input.readOnly = true;
  input.spellcheck = false;
  input.style.fontFamily = "var(--font-mono)";
  input.style.letterSpacing = ".04em";
  const copy = el("button", "btn btn-ghost", "Copy");
  copy.type = "button";
  copy.style.width = "auto";
  copy.style.marginTop = "0";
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
  area.rows = 4;
  area.spellcheck = false;
  area.autocomplete = "off";
  area.placeholder = "Paste your license key here";
  area.style.fontFamily = "var(--font-mono)";
  area.style.resize = "vertical";
  const error = el("span", "field-error", "");
  error.id = "license-key-error";
  field.append(label, area, error);
  const submit = el("button", "btn btn-primary", "Activate");
  submit.type = "submit";
  // P4-19: import the key from a file. The text only fills the field above; the person still presses
  // Activate, and the backend verifies it exactly like a pasted key.
  const picker = el("input", "");
  picker.type = "file";
  picker.accept = ".txt,.key,.lic,.license,text/plain";
  picker.hidden = true;
  const importBtn = el("button", "btn btn-ghost", "Import key file…");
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
  form.append(field, submit, importBtn, picker);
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
    submit.textContent = "Checking…";
    try {
      const status = await api.license.activate(area.value);
      notice.textContent = "";
      pushToast(status && status.customer ? `Activated for ${status.customer}.` : "License activated.", "success");
      await onActivated();
    } catch (err) {
      area.classList.add("has-error");
      error.textContent = activateErrorMessage(err);
      submit.disabled = false;
      submit.textContent = "Activate";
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
  const section = el("div", "");
  section.style.marginTop = "1.25rem";
  section.append(el("h2", "field-label", "Don't have a key yet?"));
  const intro = el("p", "auth-card-subheading", "Enter your details, then send the request from here. Without internet, copy the request or save it as a file and send it to us from another device.");
  intro.style.margin = ".25rem 0 .75rem";
  section.append(intro);

  const makeField = (id, labelText, max, placeholder) => {
    const field = el("div", "field");
    const label = el("label", "field-label", labelText);
    label.setAttribute("for", id);
    const input = el("input", "input");
    input.id = id;
    input.type = "text";
    input.maxLength = max;
    input.autocomplete = "off";
    input.placeholder = placeholder;
    field.append(label, input);
    return { field, input };
  };
  const restaurant = makeField("request-restaurant", "Restaurant name", MAX_RESTAURANT_CHARS, "Your restaurant's name");
  const contact = makeField("request-contact", "Phone or email", MAX_CONTACT_CHARS, "How we can reach you");
  const error = el("span", "field-error", "");
  error.id = "request-error";
  error.style.display = "block";
  const online = el("button", "btn btn-primary", "Send request online");
  online.type = "button";
  const copy = el("button", "btn btn-ghost", "Copy request");
  copy.type = "button";
  const save = el("button", "btn btn-ghost", "Save request file");
  save.type = "button";
  section.append(restaurant.field, contact.field, error, online, copy, save);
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
    online.textContent = "Sending…";
    try {
      const sent = await api.license.requestOnline(restaurant.input.value, contact.input.value);
      shared.showWaiting(sent);
      pushToast("Request sent. Use Check approval to see when it is approved.", "success");
    } catch (err) {
      error.textContent = onlineErrorMessage(err);
    } finally {
      online.disabled = false;
      online.textContent = "Send request online";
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
  const section = el("div", "");
  section.style.marginTop = "1.25rem";
  section.append(el("h2", "field-label", "Your request"));
  const waiting = el("p", "auth-card-subheading", "");
  waiting.id = "request-waiting";
  waiting.style.margin = ".25rem 0 .75rem";
  const checkBtn = el("button", "btn btn-ghost", "Check approval");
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
  autoRow.style.margin = ".5rem 0";
  const auto = el("input", "");
  auto.type = "checkbox";
  auto.id = "auto-check-approval";
  autoRow.append(auto, el("span", "", `Check automatically every ${Math.round(DEFAULT_INTERVAL_MS / 60000)} minutes while this screen is open`));
  section.append(waiting, checkBtn, autoRow, status);

  const hint = el("p", "auth-card-subheading", "Requested on the website instead? Paste the request ID and status token shown there.");
  hint.style.margin = ".75rem 0 .5rem";
  section.append(hint);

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
  section.append(idField.field, tokenField.field, error, save);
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
    checkBtn.textContent = "Checking…";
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
      checkBtn.textContent = "Check approval";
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

  const card = el("div", "auth-card");
  card.append(brand());
  card.append(el("h1", "auth-card-heading", "Activate NATRA"));
  card.append(el("p", "auth-card-subheading", "NATRA needs a license key for this computer before it can be used."));

  const notice = el("p", "field-error", "");
  notice.id = "activation-notice";
  notice.setAttribute("role", "status");
  notice.style.display = "block";
  if (status && status.status === "locked") notice.textContent = lockMessage(status.lock_code ?? "");
  card.append(notice);

  const body = el("div", "");
  body.id = "activation-body";
  card.append(body);
  await addMachineCode(body);
  const keyForm = addKeyForm(body, continueAfterLicense, notice);
  const shared = { showWaiting: () => {} };
  addRequestSection(body, shared);
  await addLinkSection(body, shared, continueAfterLicense);

  const recheck = el("button", "btn btn-ghost", "Check again");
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
  card.append(recheck);

  container.append(card);
}
