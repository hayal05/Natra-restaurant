// Run: node scripts/test_license_request.mjs   (no dependencies)
import assert from "node:assert/strict";
import { pastedIdsError, isRequestIdLike, requestInvalidSentence, buildRequestText, requestFieldError, isMachineCode, cleanField, MAX_RESTAURANT_CHARS, MAX_CONTACT_CHARS } from "../src/js/utils/license-request.js";

let n = 0;
const t = (name, fn) => { fn(); n += 1; };
const CODE = "ABCD-EFGH-JKLM-NP23";

t("machine code shape matches the Rust alphabet", () => {
  assert.equal(isMachineCode(CODE), true);
  for (const bad of ["abcd-efgh-jklm-np23", "ABCD-EFGH-JKLM", "ABCD-EFGH-JKLM-NP20", "ABCD-EFGH-JKLM-NPO3", "ABCDEFGHJKLMNP23", " ABCD-EFGH-JKLM-NP23", "", null, 5])
    assert.equal(isMachineCode(bad), false, String(bad));
});
t("cleanField collapses whitespace", () => {
  assert.equal(cleanField("  Cafe \n  Natra\t"), "Cafe Natra");
  assert.equal(cleanField(null), "");
});
t("field errors", () => {
  assert.equal(requestFieldError({ restaurant: "Cafe", contact: "+251911000000" }), null);
  assert.match(requestFieldError({ restaurant: "  ", contact: "x" }), /restaurant name/);
  assert.match(requestFieldError({ restaurant: "Cafe", contact: " " }), /phone number or email/);
  assert.match(requestFieldError({ restaurant: "a".repeat(MAX_RESTAURANT_CHARS + 1), contact: "x" }), /too long/);
  assert.match(requestFieldError({ restaurant: "Cafe", contact: "a".repeat(MAX_CONTACT_CHARS + 1) }), /too long/);
  assert.equal(requestFieldError({ restaurant: "a".repeat(MAX_RESTAURANT_CHARS), contact: "x" }), null);
  assert.match(requestFieldError({ restaurant: "Ca\u0000fe", contact: "x" }), /special characters/);
});
t("request text has the four lines", () => {
  const text = buildRequestText({ machineCode: CODE, restaurant: " Cafe   Natra ", contact: "me@example.com" });
  assert.equal(text, "NATRA license request\r\nMachine code: ABCD-EFGH-JKLM-NP23\r\nRestaurant: Cafe Natra\r\nContact: me@example.com\r\n");
});
t("request text refuses bad input", () => {
  assert.throws(() => buildRequestText({ machineCode: "nope", restaurant: "Cafe", contact: "x" }), /code is not available/);
  assert.throws(() => buildRequestText({ machineCode: CODE, restaurant: "", contact: "x" }), /restaurant name/);
  assert.throws(() => buildRequestText({ machineCode: CODE, restaurant: "Cafe", contact: "" }), /phone number or email/);
});
t("pasted ids", () => {
  assert.equal(pastedIdsError("req_0123456789", "tok-ABCDEFGHIJKLMNOP"), null);
  assert.equal(pastedIdsError("  req_0123456789\n", " tok-ABCDEFGHIJKLMNOP\t"), null);
  assert.match(pastedIdsError("", "tok-ABCDEFGHIJKLMNOP"), /Paste the request ID/);
  assert.match(pastedIdsError("short", "tok-ABCDEFGHIJKLMNOP"), /request ID does not look right/);
  assert.match(pastedIdsError("req 0123456789", "tok-ABCDEFGHIJKLMNOP"), /request ID does not look right/);
  assert.match(pastedIdsError("req_0123456789", ""), /Paste the status token/);
  assert.match(pastedIdsError("req_0123456789", "a b c d e f g h"), /status token does not look right/);
  assert.match(pastedIdsError(null, null), /Paste the request ID/);
  assert.equal(isRequestIdLike("a".repeat(256)), true);
  assert.equal(isRequestIdLike("a".repeat(257)), false);
  assert.equal(isRequestIdLike("abcdefg"), false);
  assert.equal(isRequestIdLike("abcdefgh\u00e9"), false);
});
t("invalid sentence from the backend error", () => {
  assert.equal(requestInvalidSentence("validation error: license request: invalid: Enter the restaurant name."), "Enter the restaurant name.");
  assert.equal(requestInvalidSentence("validation error: license request: offline"), "");
  assert.equal(requestInvalidSentence(null), "");
});

console.log(`license request tests: ${n} groups passed`);
