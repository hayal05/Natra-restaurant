// Run: node scripts/test_audit_innerhtml.mjs   (no dependencies)
// Tests the audit's own rules (scripts/audit_innerhtml.mjs): a scanner that wrongly says "safe" is worse than none.
import assert from "node:assert/strict";
import { isSafeExpr } from "./audit_innerhtml.mjs";

let n = 0;
const t = (name, fn) => { fn(); n += 1; };

t("escaped values are safe", () => {
  for (const e of ["escapeHtml(x)", " escapeHtml(item.name) ", "escapeAttr(w.id)", "escapeHtml(formatMoney(a, b))", "escapeHtml(a ? b : c)"]) {
    assert.equal(isSafeExpr(e), true, e);
  }
});
t("bare data is not safe", () => {
  for (const e of ["x", "item.name", "w.id", "formatMoney(0)", "todayIso()", "a + b", "items.map((i) => i.name).join('')"]) {
    assert.equal(isSafeExpr(e), false, e);
  }
});
t("a call that only STARTS with escapeHtml is not safe", () => {
  assert.equal(isSafeExpr("escapeHtml(a) + b"), false);
  assert.equal(isSafeExpr("escapeHtml(a) + escapeHtml(b)"), false); // conservative: write one call or two ${}
  assert.equal(isSafeExpr("notescapeHtml(a)"), false);
  assert.equal(isSafeExpr("escapeHtml(a), b"), false);
});
t("string literals and ternaries of safe branches are safe", () => {
  for (const e of ['"btn-danger"', "'x'", 'a ? "x" : "y"', 'a ? escapeHtml(b) : ""', 'a ? "x" : b ? "y" : "z"', '(a ? "x" : "y")']) {
    assert.equal(isSafeExpr(e), true, e);
  }
});
t("a ternary with an unsafe branch is not safe", () => {
  for (const e of ['a ? b : "y"', 'a ? "x" : b', 'a ? "x" : b ? "y" : c', 'a ? escapeHtml(b) : c.d']) {
    assert.equal(isSafeExpr(e), false, e);
  }
});
t("nested templates are checked inside", () => {
  assert.equal(isSafeExpr('a ? `<b>${escapeHtml(x)}</b>` : ""'), true);
  assert.equal(isSafeExpr('a ? `<b>${x}</b>` : ""'), false);
  assert.equal(isSafeExpr("`<i>${escapeHtml(x)}</i>`"), true);
  assert.equal(isSafeExpr("`<i>${x}</i>`"), false);
  assert.equal(isSafeExpr("`<i>${a ? `<u>${y}</u>` : ''}</i>`"), false);
});
t("the allowed constants are only the listed ones", () => {
  assert.equal(isSafeExpr("NAVY_BUTTON_STYLE"), true);
  assert.equal(isSafeExpr("NAVY_BUTTON_STYLES"), false);
  assert.equal(isSafeExpr("OTHER_STYLE"), false);
});
t("optional chaining and ?? do not count as a ternary", () => {
  assert.equal(isSafeExpr('a?.b'), false);
  assert.equal(isSafeExpr('a ?? "x"'), false);
});

console.log(`innerHTML audit rule tests: ${n} groups passed`);
