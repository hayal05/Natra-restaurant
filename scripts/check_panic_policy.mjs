// P5-15: guard for the panic policy (docs/PANIC_POLICY.md). Fails (exit 1) when
//  - the release profile aborts on panic again (it must say panic = "unwind");
//  - a background loop (sync, backup, archive) is started with a bare tauri::async_runtime::spawn instead of
//    crate::supervise::spawn_supervised;
//  - the panic hook is not installed in run(), or the hook prints the panic message/payload.
// Run: node scripts/check_panic_policy.mjs
import { readFileSync } from "node:fs";
const problems = [];
const read = (p) => readFileSync(p, "utf8");
const cargo = read("src-tauri/Cargo.toml");
const rel = cargo.split("[profile.release]")[1] || "";
if (!/^\s*panic\s*=\s*"unwind"/m.test(rel.split(/\n\[/)[0])) problems.push('Cargo.toml: [profile.release] must have panic = "unwind"');
if (/^\s*panic\s*=\s*"abort"/m.test(cargo)) problems.push('Cargo.toml: panic = "abort" is back');
for (const [f, fn] of [["src-tauri/src/sync/manager.rs", "start_background"], ["src-tauri/src/backup/manager.rs", "start_background"], ["src-tauri/src/backup/archive_manager.rs", "start_daily"]]) {
  const s = read(f);
  const i = s.indexOf(`pub fn ${fn}`);
  if (i < 0) { problems.push(`${f}: pub fn ${fn} not found`); continue; }
  const body = s.slice(i, i + 600);
  if (!/crate::supervise::spawn_supervised\(/.test(body)) problems.push(`${f}: ${fn} must use crate::supervise::spawn_supervised`);
  if (/async_runtime::spawn\(/.test(body)) problems.push(`${f}: ${fn} uses a bare async_runtime::spawn`);
}
const lib = read("src-tauri/src/lib.rs");
if (!/pub mod supervise;/.test(lib)) problems.push("lib.rs: mod supervise missing");
if (!/supervise::install_panic_hook\(\);/.test(lib)) problems.push("lib.rs: run() does not install the panic hook");
const sup = read("src-tauri/src/supervise.rs");
const hook = sup.slice(sup.indexOf("pub fn install_panic_hook"), sup.indexOf("#[cfg(test)]"));
if (/payload\(|downcast_ref|info\s*\.\s*to_string|\{info\}|\{:\?\},\s*info|message\(\)/.test(hook)) problems.push("supervise.rs: the panic hook prints the message/payload");
if (problems.length) { console.error("check_panic_policy FAILED:\n - " + problems.join("\n - ")); process.exit(1); }
console.log('check_panic_policy ok: release unwinds, 3 background loops supervised, hook logs the place only.');
