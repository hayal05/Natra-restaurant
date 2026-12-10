/**
 * HTML escaping for the few places that still build markup from a template string (P5-01/P5-02, see
 * docs/INNERHTML_AUDIT.md). Plain string work, so it runs in Node (scripts/test_html.mjs).
 *
 * Preferred order: (1) DOM calls with `textContent` / `.value` / `.setAttribute`; (2) a static template with
 * the data filled in afterwards with `textContent`; (3) only if neither is practical, `escapeHtml(...)` around
 * EVERY dynamic value in the template. `scripts/audit_innerhtml.mjs` fails the build on anything else.
 *
 * `escapeHtml` also escapes both kinds of quote, so its result is safe in element text AND inside a quoted
 * attribute value (`title="${escapeHtml(x)}"`). The old per-file helpers (`div.textContent` -> `div.innerHTML`)
 * left quotes alone, which is not safe inside an attribute.
 */

const ENTITIES = { "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;", "`": "&#96;" };

/** Text -> HTML-safe text (null/undefined become ""). */
export function escapeHtml(value) {
  return String(value ?? "").replace(/[&<>"'`]/g, (c) => ENTITIES[c]);
}

/** Same function, named for attribute values so a reader sees what the call is for. */
export const escapeAttr = escapeHtml;
