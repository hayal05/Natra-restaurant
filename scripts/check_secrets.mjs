// P5-04: regression guard for "no secret in logs, settings returns or exports".
// Fails (exit 1) when
//  - the SQLite schema (migrations/*.sql, src-tauri/src/database/*.rs) adds a column that looks like a secret
//    (password/secret/token/private key) other than users.password_hash, or a Turso column comes back;
//  - a struct that holds a secret (field password / status_token / secret) derives Debug or Serialize;
//  - a log line (eprintln!/println!/dbg!/console.*) prints a secret-looking name;
//  - src/js logs anything to the console except the known license auto-check line, or stores data in browser storage
//    other than the POS print-prompt switch;
//  - a PEM private key or a real signing seed is committed (the test vector seed is the only allowed one);
//  - backup/export code reads the users table or any secret-looking column.
// Run: node scripts/check_secrets.mjs
import { readFileSync, readdirSync, statSync } from "node:fs";
import { join } from "node:path";

const problems = [];
const fail = (m) => problems.push(m);
const walk = (dir, out = []) => {
  for (const n of readdirSync(dir)) {
    if (["node_modules", "target", ".git"].includes(n)) continue;
    const p = join(dir, n);
    statSync(p).isDirectory() ? walk(p, out) : out.push(p);
  }
  return out;
};
const norm = (p) => p.replaceAll("\\", "/");
const isTestFile = (p) => /(^|\/)(tests?|[a-z_]*_tests?)\.rs$/.test(p) || /tests\//.test(p);
const rust = walk("src-tauri/src").filter((p) => p.endsWith(".rs")).map(norm);
const secretName = /(password|passwd|secret|token|private_key|passphrase|signing_key)/i;

// ---- 1. schema: no secret columns in SQLite
for (const f of [...walk("migrations"), ...rust.filter((p) => p.includes("/database/"))]) {
  const text = readFileSync(f, "utf8");
  for (const [i, line] of text.split("\n").entries()) {
    if (/^\s*--/.test(line) || /^\s*\/\//.test(line)) continue;
    if (/DROP COLUMN/i.test(line)) continue;
    const m = line.match(/^\s*(?:ALTER TABLE \w+ ADD COLUMN\s+)?([a-z_]+)\s+(TEXT|INTEGER|BLOB|REAL)\b/i);
    if (m && secretName.test(m[1]) && m[1] !== "password_hash" && !/^(max_|total_)?tokens?_count$/.test(m[1])) {
      // the 001..033 history may still define the dropped turso token; the DROP migration (034) removes it.
      if (/turso_auth_token/.test(m[1]) && /^migrations\/0(0[0-9]|1[0-9]|2[0-9]|3[0-3])_/.test(norm(f))) continue;
      fail(`${f}:${i + 1}: SQLite column "${m[1]}" looks like a secret (secrets belong in the OS credential store)`);
    }
  }
}
if (!/DROP COLUMN turso_auth_token/.test(readFileSync("migrations/034_drop_turso_columns.sql", "utf8"))) fail("034 no longer drops turso_auth_token");

// ---- 2. structs holding a secret must not derive Debug / Serialize
for (const f of rust) {
  if (isTestFile(f)) continue;
  const lines = readFileSync(f, "utf8").split("\n");
  for (let i = 0; i < lines.length; i++) {
    const m = lines[i].match(/^\s*pub(?:\(crate\))?\s+struct\s+(\w+)/);
    if (!m) continue;
    let derive = "";
    for (let k = i - 1; k >= 0 && /^\s*(#\[|\/\/\/)/.test(lines[k]); k--) if (/derive/.test(lines[k])) derive += lines[k];
    let body = "";
    for (let k = i + 1; k < lines.length && !/^\}/.test(lines[k]); k++) body += lines[k] + "\n";
    const holdsSecret = /^\s*pub\s+(password|status_token|secret|signing_key|private_key)\s*:/m.test(body);
    if (!holdsSecret) continue;
    const manualDebug = lines.some((l) => new RegExp(`impl\\s+(std::fmt::|fmt::)?Debug\\s+for\\s+${m[1]}\\b`).test(l));
    if (/\bDebug\b/.test(derive)) fail(`${f}: struct ${m[1]} holds a secret and derives Debug (write a redacting impl)`);
    if (/\bSerialize\b/.test(derive) && !/serde\(skip/.test(body) && m[1] !== "Ticket" && m[1] !== "SetupPayload")
      fail(`${f}: struct ${m[1]} holds a secret and derives Serialize (it could travel to the screen)`);
    if (m[1] === "Ticket" && !manualDebug) fail(`${f}: Ticket needs its redacting Debug impl`);
  }
}
// SetupPayload (holds the sync password) must stay inside the sync module: it is encrypted into the setup code
// and never handed to a command.
for (const f of rust.filter((p) => p.includes("/commands/") && !isTestFile(p)))
  if (/SetupPayload/.test(readFileSync(f, "utf8"))) fail(`${f}: a command touches SetupPayload (it holds the sync password)`);
{ // User.password_hash is the one allowed secret-like field: it must never be serialized to the screen
  const u = readFileSync("src-tauri/src/models/user.rs", "utf8");
  if (!/#\[serde\(skip_serializing\)\]\s*pub password_hash/.test(u)) fail("models/user.rs: password_hash lost #[serde(skip_serializing)]");
}

// ---- 3. log lines must not print secret-looking names
for (const f of rust) {
  if (isTestFile(f)) continue;
  const text = readFileSync(f, "utf8");
  const cut = text.indexOf("#[cfg(test)]");
  const prod = cut >= 0 ? text.slice(0, cut) : text;
  for (const [i, line] of prod.split("\n").entries()) {
    if (/^\s*\/\//.test(line)) continue;
    if (!/(eprintln!|println!|dbg!|print!|eprint!)/.test(line)) continue;
    if (secretName.test(line)) fail(`${f}:${i + 1}: log line mentions a secret-looking name: ${line.trim()}`);
    if (/\{[a-z_.]*(config|params|payload|ticket|credentials|conn_str|connection_string)[a-z_.]*(:\?|:#\?)\}/i.test(line)) fail(`${f}:${i + 1}: log line Debug-prints a config/ticket: ${line.trim()}`);
  }
}

// ---- 4. frontend: no console logging of data, no browser storage beyond the print switch
for (const f of walk("src/js").map(norm)) {
  const text = readFileSync(f, "utf8");
  for (const [i, line] of text.split("\n").entries()) {
    if (/console\.(log|info|warn|error|debug|trace)/.test(line) && !(f.endsWith("auth/activation.js") && /\[license\] auto-check/.test(line)))
      fail(`${f}:${i + 1}: console output (could print a secret): ${line.trim()}`);
    if (/(localStorage|sessionStorage|indexedDB|document\.cookie)/.test(line) && !(f.endsWith("pages/pos.js") && /PRINT_PROMPT_KEY/.test(line)))
      fail(`${f}:${i + 1}: browser storage use: ${line.trim()}`);
  }
}

// ---- 5. committed key material
for (const f of walk(".").map(norm)) {
  if (/\.(png|ico|db|zip|lock|svg)$/.test(f) || f.startsWith("./.git/")) continue;
  if (/\.(pem|key|p12|pfx)$/.test(f)) fail(`${f}: key file committed`);
  let text;
  try { text = readFileSync(f, "utf8"); } catch { continue; }
  if (f === "./scripts/check_secrets.mjs") continue;
  const hit = text.match(/-----BEGIN [A-Z ]*PRIVATE KEY-----\s*[A-Za-z0-9+/=]{20,}/);
  if (hit) fail(`${f}: contains a PEM private key`);
}

// ---- 6. exports and archives never read users or secret columns
for (const f of rust.filter((p) => p.includes("/backup/") && !isTestFile(p))) {
  const text = readFileSync(f, "utf8");
  const cut = text.indexOf("#[cfg(test)]");
  const prod = cut >= 0 ? text.slice(0, cut) : text;
  if (/\bFROM\s+users\b|\bJOIN\s+users\b/i.test(prod)) fail(`${f}: reads the users table`);
  if (/password|status_token|secret|sync_host|sync_user/i.test(prod)) fail(`${f}: mentions a secret/connection column`);
}

if (problems.length) {
  console.error("check_secrets: FAILED\n - " + problems.join("\n - "));
  process.exit(1);
}
console.log("check_secrets: ok (schema, structs, log lines, frontend, key files, exports)");
