import * as api from "../api.js";
import { pushToast } from "../state.js";
import { firstError, isNonEmpty, minLength } from "../utils/validation.js";
import { readCaFile } from "../utils/ca-file.js";
import { navigate } from "../router.js";

export const title = "Set up";

// First run (P3-27): the person first chooses what this device is. "New restaurant" creates the
// administrator account here (the original form). "Join existing restaurant" is the second device
// of a restaurant that already exists in the cloud; its screens arrive with P3-28 / P3-31, until
// then the choice says so instead of pretending. The chooser is built with DOM calls (no HTML
// strings), so nothing here adds to the innerHTML audit.
export async function render(container) {
  showChooser(container);
}

function el(tag, className, text) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text !== undefined) node.textContent = text;
  return node;
}

function brand() {
  const row = el("div", "auth-card-brand");
  row.append(el("span", "logo-placeholder", "logo should be here"));
  const name = el("span", "brand-natra", "NATRA");
  name.style.color = "var(--color-ink)";
  name.style.fontSize = "1.05rem";
  row.append(name);
  return row;
}

function choiceButton(title, hint, className, onClick) {
  const btn = el("button", `btn ${className}`);
  btn.type = "button";
  btn.append(el("strong", "", title));
  const small = el("span", "", hint);
  small.style.display = "block";
  small.style.fontWeight = "400";
  small.style.fontSize = ".72rem";
  small.style.marginTop = ".15rem";
  btn.append(small);
  btn.style.height = "auto";
  btn.style.padding = ".8rem 1rem";
  btn.addEventListener("click", onClick);
  return btn;
}

function backButton(onClick) {
  const back = el("button", "btn btn-ghost", "Back");
  back.type = "button";
  back.addEventListener("click", onClick);
  return back;
}

function showChooser(container) {
  container.replaceChildren();
  const card = el("div", "auth-card");
  card.append(brand());
  { const h = el("h1", "auth-card-heading", "Welcome to "); h.append(el("span", "brand-natra", "NATRA")); card.append(h); }
  card.append(el("p", "auth-card-subheading", "What is this computer for?"));
  card.append(
    choiceButton("New restaurant", "Create the administrator account on this computer.", "btn-primary", () =>
      showCreateForm(container)
    )
  );
  card.append(
    choiceButton("Join existing restaurant", "Connect this computer to a restaurant that is already set up.", "btn-secondary", () =>
      showJoin(container)
    )
  );
  container.append(card);
}

function field(labelText, id, type, placeholder, hint) {
  const wrap = el("div", "field");
  const label = el("label", "field-label", labelText);
  label.htmlFor = id;
  const input = el("input", "input");
  input.id = id;
  input.name = id;
  input.type = type;
  if (placeholder) input.placeholder = placeholder;
  input.autocomplete = "off";
  wrap.append(label, input);
  if (hint) wrap.append(el("span", "auth-card-subheading", hint));
  return { wrap, input };
}

function showJoin(container) {
  container.replaceChildren();
  const card = el("div", "auth-card");
  card.append(brand());
  card.append(el("h1", "auth-card-heading", "Join existing restaurant"));
  card.append(
    el(
      "p",
      "auth-card-subheading",
      "Enter the connection details and the restaurant ID from the first computer. This computer will download the restaurant's data, then you log in with the same username and password."
    )
  );
  const form = el("form");
  form.noValidate = true;
  const host = field("Database host", "join-host", "text", "e.g. db.example.com");
  const port = field("Port", "join-port", "number", "5432");
  port.input.value = "5432";
  const dbname = field("Database name", "join-db", "text", "");
  const user = field("Database user", "join-user", "text", "");
  const password = field("Database password", "join-password", "password", "");
  password.input.autocomplete = "new-password";
  const restaurant = field("Restaurant ID", "join-restaurant", "text", "xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx", "Settings > General on the first computer shows it.");
  const ca = field("Database certificate (CA file)", "join-ca", "file", "");
  ca.input.accept = ".pem,.crt,.cer,.der";
  for (const f of [host, port, dbname, user, password, restaurant, ca]) form.append(f.wrap);
  const submit = el("button", "btn btn-primary", "Join restaurant");
  submit.type = "submit";
  form.append(submit);
  card.append(form);
  const useCode = el("button", "btn btn-secondary", "Use a setup code instead");
  useCode.type = "button";
  useCode.addEventListener("click", () => showJoinWithCode(container));
  card.append(useCode);
  card.append(backButton(() => showChooser(container)));
  container.append(card);

  form.addEventListener("submit", async (e) => {
    e.preventDefault();
    const error = firstError([
      [isNonEmpty(host.input.value.trim()), "Enter the database host."],
      [Number.isInteger(Number(port.input.value)) && Number(port.input.value) > 0 && Number(port.input.value) < 65536, "Enter a valid port."],
      [isNonEmpty(dbname.input.value.trim()), "Enter the database name."],
      [isNonEmpty(user.input.value.trim()), "Enter the database user."],
      [isNonEmpty(password.input.value), "Enter the database password."],
      [isNonEmpty(restaurant.input.value.trim()), "Enter the restaurant ID."],
    ]);
    if (error) { pushToast(error, "error"); return; }
    let caBytes = null;
    try {
      const file = ca.input.files && ca.input.files[0];
      if (file) caBytes = await readCaFile(file);
    } catch (err) {
      pushToast(err && err.message ? err.message : "Couldn't read the certificate file.", "error");
      return;
    }
    submit.disabled = true;
    submit.textContent = "Downloading…";
    try {
      const result = await api.auth.joinRestaurant(
        host.input.value.trim(), Number(port.input.value), dbname.input.value.trim(), user.input.value.trim(),
        password.input.value, restaurant.input.value.trim(), caBytes
      );
      password.input.value = "";
      pushToast(`Joined. ${result.users} account(s) available; log in with the restaurant's username and password.`, "success");
      navigate("/login");
    } catch (err) {
      pushToast(typeof err === "string" ? err : "Couldn't join the restaurant.", "error", 8000);
      submit.disabled = false;
      submit.textContent = "Join restaurant";
    }
  });
}

// Join with a setup code (P3-31): one pasted text + the passphrase chosen when it was made
// (Settings > Sync on the first computer). Built with DOM calls only (no innerHTML).
function showJoinWithCode(container) {
  container.replaceChildren();
  const card = el("div", "auth-card");
  card.append(brand());
  card.append(el("h1", "auth-card-heading", "Join with a setup code"));
  card.append(
    el(
      "p",
      "auth-card-subheading",
      "Paste the setup code made on the first computer and type its passphrase. This computer will download the restaurant's data, then you log in with the same username and password."
    )
  );
  const form = el("form");
  form.noValidate = true;
  const codeWrap = el("div", "field");
  const codeLabel = el("label", "field-label", "Setup code");
  codeLabel.htmlFor = "join-code";
  const code = el("textarea", "textarea");
  code.id = "join-code";
  code.name = "join-code";
  code.rows = 5;
  code.placeholder = "NATRA-SETUP-1:...";
  code.autocomplete = "off";
  code.spellcheck = false;
  codeWrap.append(codeLabel, code);
  const pass = field("Passphrase", "join-passphrase", "password", "", "The passphrase chosen when the code was made.");
  pass.input.autocomplete = "off";
  form.append(codeWrap, pass.wrap);
  const submit = el("button", "btn btn-primary", "Join restaurant");
  submit.type = "submit";
  form.append(submit);
  card.append(form);
  card.append(backButton(() => showJoin(container)));
  container.append(card);

  form.addEventListener("submit", async (e) => {
    e.preventDefault();
    const error = firstError([
      [isNonEmpty(code.value.trim()), "Paste the setup code."],
      [isNonEmpty(pass.input.value), "Enter the passphrase."],
    ]);
    if (error) { pushToast(error, "error"); return; }
    submit.disabled = true;
    submit.textContent = "Downloading…";
    try {
      const result = await api.auth.joinWithSetupCode(code.value.trim(), pass.input.value);
      code.value = "";
      pass.input.value = "";
      pushToast(`Joined. ${result.users} account(s) available; log in with the restaurant's username and password.`, "success");
      navigate("/login");
    } catch (err) {
      pass.input.value = "";
      pushToast(typeof err === "string" ? err : "Couldn't join the restaurant.", "error", 8000);
      submit.disabled = false;
      submit.textContent = "Join restaurant";
    }
  });
}

async function showCreateForm(container) {
  const { completeLogin } = await import("../app.js");
  container.replaceChildren();
  const card = document.createElement("div");
  card.className = "auth-card";
  card.innerHTML = `
    <div class="auth-card-brand">
      <span class="logo-placeholder">logo should be here</span>
      <span class="brand-natra" style="color:var(--color-ink);font-size:1.1rem;">NATRA</span>
    </div>
    <h1 class="auth-card-heading">Create your admin account</h1>
    <p class="auth-card-subheading">Set up the primary account for your restaurant management workspace.</p>
    <form novalidate>
      <div class="field"><label class="field-label" for="full-name">Full name</label><input class="input" id="full-name" name="fullName" type="text" placeholder="Your full name" autocomplete="name" /><span class="field-error" id="full-name-error"></span></div>
      <div class="field"><label class="field-label" for="username">Username</label><input class="input" id="username" name="username" type="text" placeholder="Choose a username" autocomplete="username" /><span class="field-error" id="username-error"></span></div>
      <div class="field"><label class="field-label" for="password">Password</label><input class="input" id="password" name="password" type="password" placeholder="At least 8 characters" autocomplete="new-password" /><span class="field-error" id="password-error"></span></div>
      <div class="field"><label class="field-label" for="confirm-password">Confirm password</label><input class="input" id="confirm-password" name="confirmPassword" type="password" autocomplete="new-password" /><span class="field-error" id="confirm-password-error"></span></div>
      <button class="btn btn-primary" type="submit">Create account</button>
    </form>
  `;
  card.appendChild(backButton(() => showChooser(container)));
  container.appendChild(card);
  const form = card.querySelector("form");
  const submitBtn = form.querySelector("button[type=submit]");
  form.addEventListener("submit", async (e) => {
    e.preventDefault(); clearErrors(form);
    const fullName = form.fullName.value.trim();
    const username = form.username.value.trim();
    const password = form.password.value;
    const confirmPassword = form.confirmPassword.value;
    const error = firstError([[isNonEmpty(fullName), "Enter a name."], [isNonEmpty(username), "Choose a username."], [minLength(password, 8), "Use at least 8 characters."], [password === confirmPassword, "Passwords don't match."]]);
    if (error) { showFieldError(form, fieldForError(error), error); return; }
    submitBtn.disabled = true; submitBtn.textContent = "Creating…";
    try {
      const user = await api.auth.initializeAdmin(username, password, fullName);
      await completeLogin(user);
    } catch (err) {
      pushToast(typeof err === "string" ? err : "Couldn't create the admin account.", "error");
      submitBtn.disabled = false; submitBtn.textContent = "Create account";
    }
  });
}

function fieldForError(message) {
  if (message.includes("name")) return "full-name";
  if (message.includes("username")) return "username";
  if (message.includes("characters")) return "password";
  if (message.includes("match")) return "confirm-password";
  return "full-name";
}
function showFieldError(form, fieldId, message) {
  const input = form.querySelector(`#${fieldId}`); const errorEl = form.querySelector(`#${fieldId}-error`);
  if (input) input.classList.add("has-error"); if (errorEl) errorEl.textContent = message;
}
function clearErrors(form) {
  form.querySelectorAll(".input").forEach((el) => el.classList.remove("has-error"));
  form.querySelectorAll(".field-error").forEach((el) => (el.textContent = ""));
}
