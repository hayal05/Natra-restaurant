// P5-18: guard for "a newer build installed over an older one keeps the data" (docs/UPDATE_PATH.md). Fails (exit 1) when
//  - package.json, src-tauri/Cargo.toml and tauri.conf.json disagree on the version (an installer whose version is not
//    higher than the installed one is not treated as an upgrade);
//  - the app identifier changed from com.natratech.restaurant (it names the data folder, the Windows uninstall entry
//    and the MSI upgrade code: a new one makes an install side by side with NO data);
//  - Rust code reads or writes next to the program (current_exe / resource_dir / current_dir): that folder is replaced
//    by every update, the data folder is not;
//  - the newer-database guard is missing from Db::init, or startup errors are not written to startup-error.txt;
//  - the release workflow does not check that the tag equals the version.
// Optional: node scripts/check_update_path.mjs v0.2.0   (also checks that a tag matches; used by the release workflow)
import { readFileSync, readdirSync, statSync } from "node:fs";
import { join } from "node:path";
const problems = [];
const read = (p) => readFileSync(p, "utf8");
const pkg = JSON.parse(read("package.json")).version;
const conf = JSON.parse(read("src-tauri/tauri.conf.json"));
const cargo = (read("src-tauri/Cargo.toml").match(/^\[package\][\s\S]*?^version\s*=\s*"([^"]+)"/m) || [])[1];
const semver = /^\d+\.\d+\.\d+$/;
for (const [name, v] of [["package.json", pkg], ["Cargo.toml", cargo], ["tauri.conf.json", conf.version]]) {
  if (!v || !semver.test(v)) problems.push(`${name}: version "${v}" is not MAJOR.MINOR.PATCH`);
}
if (pkg !== cargo || pkg !== conf.version) problems.push(`versions differ: package.json ${pkg}, Cargo.toml ${cargo}, tauri.conf.json ${conf.version}`);
const tag = process.argv[2];
if (tag && tag.replace(/^v/, "") !== conf.version) problems.push(`tag ${tag} does not match the app version ${conf.version}`);
if (conf.identifier !== "com.natratech.restaurant") problems.push(`tauri.conf.json: identifier is "${conf.identifier}" (must stay com.natratech.restaurant, it names the data folder)`);
if (/upgradeCode|"wix"\s*:\s*\{[^}]*upgradeCode/.test(read("src-tauri/tauri.conf.json"))) problems.push("tauri.conf.json: a custom upgradeCode must never change once installers are out");
const walk = (d) => readdirSync(d).flatMap((f) => { const p = join(d, f); return statSync(p).isDirectory() ? walk(p) : p.endsWith(".rs") ? [p] : []; });
for (const f of walk("src-tauri/src")) {
  const code = read(f).split("\n").map((l) => l.replace(/\/\/.*$/, "")).join("\n");
  const m = code.match(/\b(current_exe|resource_dir|current_dir)\s*\(/);
  if (m) problems.push(`${f}: uses ${m[1]}() (data must live in the app data folder, not next to the program)`);
}
const conn = read("src-tauri/src/database/connection.rs");
const initBody = conn.slice(conn.indexOf("pub fn init("), conn.indexOf("pub fn init_in_memory"));
const iGuard = initBody.indexOf("refuse_newer_database");
const iBackup = initBody.indexOf("backup_if_needed");
const iRun = initBody.indexOf("migrations::run(");
if (iGuard < 0) problems.push("connection.rs: Db::init does not call refuse_newer_database");
else if (!(iGuard < iBackup && iBackup < iRun)) problems.push("connection.rs: order must be refuse_newer_database, backup_if_needed, migrations::run");
if (!/startup-error\.txt/.test(read("src-tauri/src/lib.rs"))) problems.push("lib.rs: a failed start must leave startup-error.txt");
const rel = read(".github/workflows/release.yml");
if (!/check_update_path\.mjs\s+\$\{\{\s*github\.ref_name\s*\}\}/.test(rel)) problems.push("release.yml: no step runs check_update_path.mjs with the tag");
if (problems.length) { console.error("check_update_path FAILED:\n - " + problems.join("\n - ")); process.exit(1); }
console.log(`check_update_path ok: version ${conf.version} in 3 files, identifier stable, no program-folder paths, newer-data guard + startup-error.txt in place${tag ? `, tag ${tag} matches` : ""}.`);
