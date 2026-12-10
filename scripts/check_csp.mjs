// P5-03: guards the strict CSP. Fails (exit 1) when
//  - tauri.conf.json has no CSP, or it allows script/style 'unsafe-inline' / 'unsafe-eval' / '*' / remote hosts, or lacks a required directive;
//  - src/ has something the CSP would block: inline <script>/<style> (index.html or JS templates), on*= attributes,
//    javascript: URLs, eval/new Function, string timers, fetch/XHR/WebSocket (the webview talks to Rust through invoke only).
// Run: node scripts/check_csp.mjs
import { readFileSync, readdirSync, statSync } from "node:fs";
import { join } from "node:path";

const problems = [];
const fail = (m) => problems.push(m);

// ---- 1. the policy itself
const conf = JSON.parse(readFileSync("src-tauri/tauri.conf.json", "utf8"));
const csp = conf?.app?.security?.csp;
if (typeof csp !== "string" || !csp.trim()) fail("tauri.conf.json: app.security.csp is missing/null");
else {
  const d = {};
  for (const part of csp.split(";").map((s) => s.trim()).filter(Boolean)) {
    const [name, ...vals] = part.split(/\s+/);
    d[name] = vals;
  }
  const need = ["default-src", "script-src", "style-src", "connect-src", "object-src", "base-uri", "form-action", "frame-ancestors"];
  for (const n of need) if (!d[n]) fail(`CSP: directive ${n} missing`);
  for (const n of ["default-src", "script-src", "style-src", "connect-src"]) {
    for (const v of d[n] || []) {
      if (/unsafe-eval|^\*$/.test(v) || /^https?:\/\/(?!ipc\.localhost$)/.test(v) && !/^http:\/\/ipc\.localhost$/.test(v)) fail(`CSP: ${n} allows ${v}`);
    }
  }
  for (const n of ["script-src", "style-src", "default-src"]) {
    if ((d[n] || []).includes("'unsafe-inline'")) fail(`CSP: ${n} must not allow 'unsafe-inline' (only style-src-attr may)`);
  }
  if (!(d["script-src"] || []).includes("'self'")) fail("CSP: script-src must be 'self'");
  if (!(d["connect-src"] || []).some((v) => v === "ipc:" || v === "http://ipc.localhost")) fail("CSP: connect-src must allow ipc: (Tauri invoke)");
  for (const n of ["object-src", "base-uri", "form-action", "frame-ancestors"]) {
    if ((d[n] || []).join(" ") !== "'none'") fail(`CSP: ${n} should be 'none'`);
  }
}

// ---- 2. the sources
function walk(dir, out = []) {
  for (const f of readdirSync(dir)) {
    const p = join(dir, f);
    statSync(p).isDirectory() ? walk(p, out) : out.push(p);
  }
  return out;
}
const rules = [
  [/<script\b(?![^>]*\bsrc=)/i, "inline <script>"],
  [/<style[\s>]/i, "inline <style> block (put it in src/css/*.css and <link> it)"],
  [/\son[a-z]+\s*=\s*["'`]/i, "inline on*= event attribute (set the handler from JS)"],
  [/javascript:/i, "javascript: URL"],
  [/\beval\s*\(|new\s+Function\s*\(/, "eval / new Function"],
  [/\bset(?:Timeout|Interval)\s*\(\s*["'`]/, "string passed to setTimeout/setInterval"],
  [/\bfetch\s*\(|XMLHttpRequest|new\s+WebSocket|EventSource|sendBeacon/, "network call from the webview (use invoke)"],
  [/@import|url\(\s*["']?https?:/i, "remote CSS import/url"],
];
for (const file of walk("src").filter((f) => /\.(js|mjs|html|css)$/.test(f))) {
  const text = readFileSync(file, "utf8");
  const lines = text.split("\n");
  lines.forEach((line, i) => {
    const t = line.trim();
    if (t.startsWith("//") || t.startsWith("*") || t.startsWith("/*")) return; // comments
    for (const [re, label] of rules) {
      if (file.endsWith(".css") && !/remote CSS/.test(label)) continue;
      if (re.test(line)) fail(`${file}:${i + 1}: ${label}`);
    }
  });
  if (file.endsWith(".html")) {
    for (const m of text.matchAll(/<(?:script|link|img)\b[^>]*\b(?:src|href)=["'](https?:)?\/\/[^"']+/gi)) fail(`${file}: remote resource ${m[0]}`);
  }
}

if (problems.length) {
  console.error("CSP check FAILED:\n - " + problems.join("\n - "));
  process.exit(1);
}
console.log("CSP check ok: strict policy set, no inline script/style, no on*= handlers, no eval, no webview network calls.");
