// Run: node scripts/audit_innerhtml.mjs [--markdown]     (no dependencies)
//
// Finds every `.innerHTML` / `.outerHTML` / `insertAdjacentHTML` / `document.write` in src/ and decides, per
// site, whether untrusted data could reach the markup (docs/INNERHTML_AUDIT.md, P5-01/P5-02). Exit code 1 if any
// site is UNSAFE, so `scripts/check.ps1` fails on a new unescaped one.
//
// Kinds:  clear (= "")  | static (no ${}) | escaped (every ${} is safe) | read (reading innerHTML) | UNSAFE
// A `${}` is SAFE when it is: escapeHtml(...) / escapeAttr(...) around the whole expression; a string literal;
// a ternary whose branches are safe; a nested template whose own ${} are safe; or an entry of ALLOWED_CONSTANTS.
// Anything else (a bare variable, a .map().join() block, a call that returns text) is UNSAFE: wrap it, or build
// the node with DOM calls. The scanner is deliberately conservative.
import { readdirSync, readFileSync, statSync } from "node:fs";
import { join, relative } from "node:path";
import { fileURLToPath } from "node:url";

const ROOT = fileURLToPath(new URL("..", import.meta.url));
const SRC = join(ROOT, "src");

/** Expressions that are fixed strings written in our own source, never data. Keep this list short. */
export const ALLOWED_CONSTANTS = new Map([
  ["NAVY_BUTTON_STYLE", "const CSS string in pages/items.js"],
]);

/** Whole right-hand sides that are fixed markup written in our own source (an SVG icon table), never data. */
export const ALLOWED_RHS = new Map([
  ['ICONS[item.icon] ?? ""', "fixed SVG strings in components/sidebar.js"],
  ["PENCIL_ICON", "fixed SVG string in pages/items.js"],
]);

function walk(dir, out = []) {
  for (const name of readdirSync(dir)) {
    const path = join(dir, name);
    if (statSync(path).isDirectory()) walk(path, out);
    else if (/\.(js|html)$/.test(name)) out.push(path);
  }
  return out;
}

// ---- tiny JS scanner -------------------------------------------------------------------------------------------

/** Index just past the string literal that starts at `i` ("..." or '...'). */
function skipString(s, i) {
  const q = s[i];
  i += 1;
  while (i < s.length && s[i] !== q) i += s[i] === "\\" ? 2 : 1;
  return i + 1;
}

/** For a template literal starting at `i` (a backtick): {end: index past the closing backtick, exprs: [..]}. */
function parseTemplate(s, i) {
  const exprs = [];
  i += 1;
  while (i < s.length && s[i] !== "`") {
    if (s[i] === "\\") { i += 2; continue; }
    if (s[i] === "$" && s[i + 1] === "{") {
      let depth = 1;
      let j = i + 2;
      while (j < s.length && depth > 0) {
        const c = s[j];
        if (c === '"' || c === "'") { j = skipString(s, j); continue; }
        if (c === "`") { j = parseTemplate(s, j).end; continue; }
        if (c === "{") depth += 1;
        else if (c === "}") depth -= 1;
        j += 1;
      }
      exprs.push(s.slice(i + 2, j - 1));
      i = j;
      continue;
    }
    i += 1;
  }
  return { end: i + 1, exprs };
}

/** Calls `visit(char, index, depth)` for every character at any depth outside strings/templates. */
function scanTop(expr, visit) {
  let depth = 0;
  for (let i = 0; i < expr.length; ) {
    const c = expr[i];
    if (c === '"' || c === "'") { i = skipString(expr, i); continue; }
    if (c === "`") { i = parseTemplate(expr, i).end; continue; }
    if ("([{".includes(c)) depth += 1;
    else if (")]}".includes(c)) depth -= 1;
    const stop = visit(c, i, depth);
    if (stop === true) return;
    i += 1;
  }
}

function isWholeCall(expr, name) {
  if (!expr.startsWith(`${name}(`)) return false;
  let closeAt = -1;
  scanTop(expr, (c, i, depth) => {
    if (c === ")" && depth === 0 && closeAt === -1 && i > name.length) { closeAt = i; return true; }
    return false;
  });
  return closeAt === expr.length - 1;
}

function isStringLiteral(expr) {
  return (expr[0] === '"' || expr[0] === "'") && skipString(expr, 0) === expr.length;
}

export function isSafeExpr(raw) {
  const expr = raw.trim();
  if (!expr) return true;
  if (ALLOWED_CONSTANTS.has(expr)) return true;
  if (isWholeCall(expr, "escapeHtml") || isWholeCall(expr, "escapeAttr")) return true;
  if (isStringLiteral(expr)) return true;
  if (expr[0] === "`" && parseTemplate(expr, 0).end === expr.length) {
    return parseTemplate(expr, 0).exprs.every(isSafeExpr);
  }
  if (expr[0] === "(" && expr.endsWith(")")) {
    // a fully parenthesised expression
    let closes = -1;
    scanTop(expr, (c, i, depth) => { if (c === ")" && depth === 0) { closes = i; return true; } return false; });
    if (closes === expr.length - 1) return isSafeExpr(expr.slice(1, -1));
  }
  // cond ? a : b  (the condition may be anything: it is only a boolean, its VALUE is never output)
  let q = -1;
  scanTop(expr, (c, i, depth) => {
    if (depth === 0 && c === "?" && expr[i + 1] !== "?" && expr[i + 1] !== "." && expr[i - 1] !== "?") { q = i; return true; }
    return false;
  });
  if (q !== -1) {
    let nested = 0;
    let colon = -1;
    scanTop(expr, (c, i, depth) => {
      if (i <= q || depth !== 0) return false;
      if (c === "?" && expr[i + 1] !== "?" && expr[i + 1] !== "." && expr[i - 1] !== "?") nested += 1;
      else if (c === ":") { if (nested === 0) { colon = i; return true; } nested -= 1; }
      return false;
    });
    if (colon !== -1) return isSafeExpr(expr.slice(q + 1, colon)) && isSafeExpr(expr.slice(colon + 1));
  }
  return false;
}

// ---- find the sites --------------------------------------------------------------------------------------------

const lineOf = (text, index) => text.slice(0, index).split("\n").length;

function analyseFile(path) {
  const text = readFileSync(path, "utf8");
  const sites = [];
  const rel = relative(ROOT, path).replaceAll("\\", "/");

  // assignments: x.innerHTML = ... / += ...
  const assign = /\.(innerHTML|outerHTML)\s*(\+?=)(?!=)/g;
  let m;
  const assignedAt = new Set();
  while ((m = assign.exec(text))) {
    assignedAt.add(m.index);
    let i = m.index + m[0].length;
    while (/\s/.test(text[i])) i += 1;
    const line = lineOf(text, m.index);
    let kind;
    let bad = [];
    if (text[i] === "`") {
      const { exprs } = parseTemplate(text, i);
      if (exprs.length === 0) kind = "static";
      else {
        bad = exprs.filter((e) => !isSafeExpr(e));
        kind = bad.length ? "UNSAFE" : "escaped";
      }
    } else if (text[i] === '"' || text[i] === "'") {
      const end = skipString(text, i);
      const after = text.slice(end).match(/^\s*(.)/);
      if (after && after[1] !== ";" && after[1] !== "," && after[1] !== "}" && after[1] !== ")") {
        kind = "UNSAFE";
        bad = ["string joined with another expression"];
      } else kind = text.slice(i + 1, end - 1) === "" ? "clear" : "static";
    } else {
      kind = "UNSAFE";
      let stmtEnd = i;
      scanTop(text.slice(i), (c, k, depth) => { if (c === ";" && depth === 0) { stmtEnd = i + k; return true; } return false; });
      if (ALLOWED_RHS.has(text.slice(i, stmtEnd).trim())) {
        kind = "static";
      } else bad = [text.slice(i, Math.min(stmtEnd, i + 70)).replace(/\s+/g, " ") + " (not a template: build it with DOM calls or a template + escapeHtml)"];
    }
    sites.push({ file: rel, line, kind, bad, what: m[1] });
  }

  // reads: x.innerHTML that is not an assignment (and not inside a // comment line)
  const read = /\.innerHTML\b/g;
  while ((m = read.exec(text))) {
    const lineStart = text.lastIndexOf("\n", m.index) + 1;
    if (/^\s*(\/\/|\*|\/\*)/.test(text.slice(lineStart, m.index + 1))) continue;
    if ([...assignedAt].some((a) => a === m.index)) continue;
    sites.push({ file: rel, line: lineOf(text, m.index), kind: "read", bad: [], what: "innerHTML" });
  }

  // escape helpers must be THE shared one (utils/html.js escapes quotes too); a local copy is not trusted
  if (!rel.endsWith("src/js/utils/html.js")) {
    const local = /(?:function\s+(escapeHtml|escapeAttr)\b|(?:const|let|var)\s+(escapeHtml|escapeAttr)\s*=)/g;
    while ((m = local.exec(text))) {
      sites.push({ file: rel, line: lineOf(text, m.index), kind: "UNSAFE", bad: [`local ${m[1] ?? m[2]} (import it from utils/html.js)`], what: "helper" });
    }
    const uses = /\b(escapeHtml|escapeAttr)\s*\(/g;
    // `./html.js` counts only for a file that sits next to utils/html.js itself.
    const sibling = rel.replace(/\\/g, "/").startsWith("src/js/utils/") ? "|\\.\\/html\\.js" : "";
    const imported = new RegExp(`import\\s*\\{[^}]*\\}\\s*from\\s*["'](?:[^"']*utils\\/html\\.js${sibling})["']`).exec(text);
    const importedNames = imported ? imported[0] : "";
    const seen = new Set();
    while ((m = uses.exec(text))) {
      const lineStart = text.lastIndexOf("\n", m.index) + 1;
      if (/^\s*(\/\/|\*|\/\*)/.test(text.slice(lineStart, m.index + 1))) continue;
      if (/function\s+$/.test(text.slice(Math.max(0, m.index - 12), m.index))) continue;
      if (!new RegExp(`\\b${m[1]}\\b`).test(importedNames) && !seen.has(m[1]) && !new RegExp(`(function\\s+|(?:const|let|var)\\s+)${m[1]}\\b`).test(text)) {
        seen.add(m[1]);
        sites.push({ file: rel, line: lineOf(text, m.index), kind: "UNSAFE", bad: [`${m[1]} used but not imported from utils/html.js`], what: "helper" });
      }
    }
  }

  // other dangerous sinks
  for (const sink of [/insertAdjacentHTML\s*\(/g, /document\.write(ln)?\s*\(/g, /\beval\s*\(/g, /new Function\s*\(/g]) {
    while ((m = sink.exec(text))) {
      const lineStart = text.lastIndexOf("\n", m.index) + 1;
      if (/^\s*(\/\/|\*|\/\*)/.test(text.slice(lineStart, m.index + 1))) continue;
      sites.push({ file: rel, line: lineOf(text, m.index), kind: "UNSAFE", bad: [m[0]], what: m[0] });
    }
  }
  return sites;
}

export function auditAll() {
  const sites = walk(SRC).flatMap(analyseFile);
  sites.sort((a, b) => (a.file === b.file ? a.line - b.line : a.file.localeCompare(b.file)));
  return sites;
}

function summary(sites) {
  const counts = {};
  for (const s of sites) counts[s.kind] = (counts[s.kind] ?? 0) + 1;
  return counts;
}

if (process.argv[1] && fileURLToPath(import.meta.url) === process.argv[1]) {
  const sites = auditAll();
  const counts = summary(sites);
  if (process.argv.includes("--markdown")) {
    console.log("| # | File:line | Kind | Status |");
    console.log("|---|---|---|---|");
    sites.forEach((s, i) => console.log(`| ${i + 1} | \`${s.file}:${s.line}\` | ${s.kind} | ${s.kind === "UNSAFE" ? "TODO" : "ok"} |`));
    console.log("");
  }
  console.log(`innerHTML audit: ${sites.length} sites`, JSON.stringify(counts));
  const unsafe = sites.filter((s) => s.kind === "UNSAFE");
  for (const s of unsafe) console.log(`  UNSAFE ${s.file}:${s.line}  ${s.bad.map((b) => b.trim().slice(0, 90)).join(" | ")}`);
  process.exit(unsafe.length ? 1 : 0);
}
