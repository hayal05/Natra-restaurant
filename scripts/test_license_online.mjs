// Run: node scripts/test_license_online.mjs   (no dependencies)
import assert from "node:assert/strict";
import { onlineErrorCode, onlineErrorMessage, isNetworkCode, checkOutcome } from "../src/js/utils/license-online.js";

let n = 0;
const t = (name, fn) => { fn(); n += 1; };
const err = (code) => `validation error: license request: ${code}`;

t("the code is read from the backend text", () => {
  assert.equal(onlineErrorCode(err("offline")), "offline");
  assert.equal(onlineErrorCode("  Validation error: license request: TIMEOUT \n"), "TIMEOUT");
  assert.equal(onlineErrorCode(err("invalid: Enter the restaurant name.")), "invalid: Enter the restaurant name.");
  for (const e of ["validation error: license: expired", "", "offline", null, undefined, 7, { message: "x" }]) {
    assert.equal(onlineErrorCode(e), "", String(e));
  }
});
t("network failures say 'no internet' and point to the two manual ways", () => {
  for (const code of ["offline", "timeout", "network", "too_big", "bad_response"]) {
    const text = onlineErrorMessage(err(code));
    assert.match(text, /paste the key by hand/i, code);
    assert.match(text, /request file/i, code);
  }
  assert.match(onlineErrorMessage(err("offline")), /^No internet connection\./);
  assert.match(onlineErrorMessage(err("OFFLINE")), /^No internet connection\./);
  assert.match(onlineErrorMessage(err("timeout")), /did not answer in time/);
});
t("isNetworkCode is true only for reach-the-website codes", () => {
  for (const c of ["offline", "timeout", "network", "too_big", "bad_response", "OFFLINE"]) assert.equal(isNetworkCode(c), true, c);
  for (const c of ["rate_limited", "refused", "no_request", "machine_id", "storage", "", "invalid: x"]) assert.equal(isNetworkCode(c), false, c);
});
t("other codes have their own sentence", () => {
  assert.match(onlineErrorMessage(err("rate_limited")), /Too many tries/);
  assert.match(onlineErrorMessage(err("refused")), /did not accept/);
  assert.match(onlineErrorMessage(err("no_request")), /No request is waiting/);
  assert.match(onlineErrorMessage(err("machine_id")), /this computer's code/);
  assert.match(onlineErrorMessage(err("storage")), /data folder/);
});
t("our own validation sentence is shown as it is", () => {
  assert.equal(onlineErrorMessage(err("invalid: Enter the restaurant name.")), "Enter the restaurant name.");
  assert.equal(onlineErrorMessage(err("invalid: ")), "Check the details you typed.");
});
t("unknown codes and foreign errors still give a sentence", () => {
  assert.match(onlineErrorMessage(err("zzz")), /\(zzz\)/);
  assert.equal(onlineErrorMessage("Tauri bridge is not available in this context."), "Tauri bridge is not available in this context.");
  for (const e of [undefined, null, "", "   ", 42]) assert.match(onlineErrorMessage(e), /paste the key by hand/i, String(e));
});

t("check outcome: activated", () => {
  const o = checkOutcome({ status: "approved", reason: "", activated: true, key_error: "", activation: { customer: "Cafe Lalibela" } });
  assert.equal(o.kind, "activated");
  assert.match(o.message, /activated for Cafe Lalibela/);
  assert.equal(checkOutcome({ status: "approved", activated: true, activation: null }).kind, "activated");
});
t("check outcome: approved but the key was refused locally says why", () => {
  for (const [code, re] of [["bad_signature", /not genuine/], ["wrong_machine", /different computer/], ["expired", /expired/], ["clock_rolled_back", /clock/]]) {
    const o = checkOutcome({ status: "approved", reason: "", activated: false, key_error: code, activation: null });
    assert.equal(o.kind, "key_refused", code);
    assert.match(o.message, /approved your request, but the key/, code);
    assert.match(o.message, re, code);
  }
  assert.equal(checkOutcome({ status: "approved", activated: false }).kind, "key_refused");
});
t("check outcome: pending, rejected (with and without a reason), unknown", () => {
  assert.equal(checkOutcome({ status: "pending" }).kind, "pending");
  assert.match(checkOutcome({ status: "pending" }).message, /Still waiting/);
  const r = checkOutcome({ status: "rejected", reason: "Not a customer" });
  assert.equal(r.kind, "rejected");
  assert.match(r.message, /not approved\. Reason: Not a customer/);
  assert.doesNotMatch(checkOutcome({ status: "rejected", reason: "" }).message, /Reason/);
  assert.equal(checkOutcome({ status: "unknown" }).kind, "unknown");
  for (const bad of [null, undefined, "x", 3, {}, { status: "weird" }]) assert.equal(checkOutcome(bad).kind, "unknown", String(bad));
});
t("check outcome never shows a key", () => {
  const o = checkOutcome({ status: "approved", activated: false, key_error: "bad_signature", license: "abc.def" });
  assert.doesNotMatch(o.message, /abc\.def/);
});

console.log(`license online tests: ${n} groups passed`);
