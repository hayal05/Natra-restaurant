// Run: node scripts/test_html.mjs   (no dependencies)
import assert from "node:assert/strict";
import { escapeHtml, escapeAttr } from "../src/js/utils/html.js";

let n = 0;
const t = (name, fn) => { fn(); n += 1; };

t("the five dangerous characters (and the backtick) are escaped", () => {
  assert.equal(escapeHtml(`<script>alert("x")</script>`), "&lt;script&gt;alert(&quot;x&quot;)&lt;/script&gt;");
  assert.equal(escapeHtml(`Tom & Jerry's`), "Tom &amp; Jerry&#39;s");
  assert.equal(escapeHtml("a`b"), "a&#96;b");
});
t("already-escaped text is escaped again (no double-decoding trick)", () => {
  assert.equal(escapeHtml("&lt;b&gt;"), "&amp;lt;b&amp;gt;");
});
t("null, undefined and numbers are fine", () => {
  assert.equal(escapeHtml(null), "");
  assert.equal(escapeHtml(undefined), "");
  assert.equal(escapeHtml(0), "0");
  assert.equal(escapeHtml(12.5), "12.5");
  assert.equal(escapeHtml(false), "false");
});
t("the result can sit in a double- or single-quoted attribute", () => {
  const evil = `" onmouseover="alert(1)`;
  const out = escapeAttr(evil);
  assert.ok(!out.includes('"'));
  assert.equal(`<a title="${out}">`.match(/"/g).length, 2);
  const evil2 = `' onfocus='alert(1)`;
  assert.ok(!escapeAttr(evil2).includes("'"));
});
t("plain text and unicode are untouched", () => {
  assert.equal(escapeHtml("Café ጠዋት 100 ETB"), "Café ጠዋት 100 ETB");
});
t("escapeAttr is the same function", () => {
  assert.equal(escapeAttr, escapeHtml);
});

console.log(`html escape tests: ${n} groups passed`);
