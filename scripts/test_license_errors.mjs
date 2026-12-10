// Run: node scripts/test_license_errors.mjs   (no dependencies)
import assert from "node:assert/strict";
import { isLicenseProblem, licenseLockCode, lockMessage, activateErrorCode, activateErrorMessage, keyLooksPasted, licenseDate, expiryInfo, licenseSummary, LICENSE_REQUIRED_TEXT, LICENSE_LOCKED_PREFIX } from "../src/js/utils/license.js";

let n = 0;
const t = (name, fn) => { fn(); n += 1; };

t("the backend texts are the agreed ones", () => {
  assert.equal(LICENSE_REQUIRED_TEXT, "license required");
  assert.equal(LICENSE_LOCKED_PREFIX, "license locked: ");
});
t("license errors are recognised", () => {
  for (const e of [
    "authentication error: license required",
    "license required",
    "  Authentication error: License Required \n",
    "authentication error: license locked: expired",
    "authentication error: license locked: wrong_machine",
  ]) assert.equal(isLicenseProblem(e), true, e);
});
t("other errors are not", () => {
  for (const e of [
    "authentication error: not logged in",
    "authentication error: invalid username or password",
    "authentication error: license locked: ", // no code
    "validation error: license: expired", // an activate refusal, shown in place, not a lock
    "validation error: license required",
    "license requirement unclear",
    "", null, undefined, 42, { message: "license required" },
  ]) assert.equal(isLicenseProblem(e), false, String(e));
});
t("lock code is extracted", () => {
  assert.equal(licenseLockCode("authentication error: license locked: expired"), "expired");
  assert.equal(licenseLockCode("authentication error: license required"), "");
  assert.equal(licenseLockCode(null), "");
});
t("messages: known, empty and unknown codes", () => {
  assert.match(lockMessage("wrong_machine"), /different computer/);
  assert.match(lockMessage("expired"), /expired/);
  assert.match(lockMessage(""), /license is required/i);
  assert.match(lockMessage("zzz"), /\(zzz\)/);
});
t("activate refusals: code and message", () => {
  assert.equal(activateErrorCode("validation error: license: wrong_machine"), "wrong_machine");
  assert.equal(activateErrorCode("Validation error: license: EXPIRED "), "expired");
  assert.equal(activateErrorCode("authentication error: license required"), "");
  assert.equal(activateErrorCode(null), "");
  assert.match(activateErrorMessage("validation error: license: bad_signature"), /not genuine/);
  assert.match(activateErrorMessage("validation error: license: wrong_machine"), /different computer/);
  assert.match(activateErrorMessage("validation error: license: expired"), /expired/);
  assert.match(activateErrorMessage("validation error: license: malformed"), /damaged|incomplete/);
  assert.equal(activateErrorMessage("Tauri bridge is not available in this context."), "Tauri bridge is not available in this context.");
  assert.equal(activateErrorMessage(undefined), "Couldn't activate. Try again.");
});
t("keyLooksPasted ignores whitespace", () => {
  assert.equal(keyLooksPasted("  \n\t "), false);
  assert.equal(keyLooksPasted(""), false);
  assert.equal(keyLooksPasted(null), false);
  assert.equal(keyLooksPasted(" abc.def \n"), true);
});

t("licenseDate keeps the UTC date only", () => {
  assert.equal(licenseDate("2027-01-31T23:59:59Z"), "2027-01-31");
  for (const bad of ["", "2027-01-31", "yesterday", null, undefined, 5]) assert.equal(licenseDate(bad), "");
});
t("expiryInfo: perpetual, far, soon, last second, expired", () => {
  const now = Date.parse("2026-12-09T09:00:00Z");
  assert.deepEqual(expiryInfo(null, now), { text: "Never (perpetual license)", kind: "ok" });
  assert.deepEqual(expiryInfo(undefined, now), { text: "Never (perpetual license)", kind: "ok" });
  assert.deepEqual(expiryInfo("2027-12-09T09:00:00Z", now), { text: "2027-12-09", kind: "ok" });
  assert.deepEqual(expiryInfo("2026-12-20T00:00:00Z", now), { text: "2026-12-20 (11 days left)", kind: "soon" });
  assert.deepEqual(expiryInfo("2027-01-08T09:00:00Z", now), { text: "2027-01-08 (30 days left)", kind: "soon" });
  assert.equal(expiryInfo("2027-01-08T09:00:01Z", now).kind, "ok"); // 31 days
  assert.equal(expiryInfo("2026-12-10T08:00:00Z", now).text, "2026-12-10 (1 day left)");
  assert.equal(expiryInfo("2026-12-09T09:00:00Z", now).kind, "soon"); // the exact last second is still valid
  assert.deepEqual(expiryInfo("2026-12-09T08:59:59Z", now), { text: "2026-12-09 (expired)", kind: "expired" });
  assert.equal(expiryInfo("garbage", now).text, "Unknown");
  assert.equal(expiryInfo("2027-01-01T00:00:00Z", NaN).text, "Unknown");
});
t("licenseSummary: active, expiring, expired", () => {
  const now = Date.parse("2026-12-09T09:00:00Z");
  const base = { status: "active", lock_code: null, customer: "Cafe Natra", license_id: "L-0001", issued: "2026-12-01T10:00:00Z", expires: null };
  const a = licenseSummary(base, now);
  assert.deepEqual(a.badge, { text: "Active", kind: "ok" });
  assert.deepEqual(a.rows.map((r) => r.label), ["Licensed to", "License ID", "Issued", "Expires"]);
  assert.equal(a.rows[0].value, "Cafe Natra");
  assert.equal(a.rows[1].value, "L-0001");
  assert.equal(a.rows[2].value, "2026-12-01");
  assert.match(a.rows[3].value, /perpetual/);
  assert.equal(a.note, "");
  const soon = licenseSummary({ ...base, expires: "2026-12-15T00:00:00Z" }, now);
  assert.equal(soon.badge.kind, "warn");
  assert.match(soon.note, /renewal/);
  const gone = licenseSummary({ ...base, expires: "2026-11-01T00:00:00Z" }, now);
  assert.deepEqual(gone.badge, { text: "Expired", kind: "bad" });
});
t("licenseSummary: locked, no key, junk; no facts or key without an active license", () => {
  const now = Date.now();
  const locked = licenseSummary({ status: "locked", lock_code: "wrong_machine", customer: "X" }, now);
  assert.deepEqual(locked.badge, { text: "Locked", kind: "bad" });
  assert.deepEqual(locked.rows, []);
  assert.match(locked.note, /different computer/);
  const none = licenseSummary({ status: "no_key" }, now);
  assert.deepEqual(none.badge, { text: "Not activated", kind: "none" });
  assert.deepEqual(none.rows, []);
  for (const junk of [null, undefined, "x", 3, {}, { status: "weird" }]) {
    const j = licenseSummary(junk, now);
    assert.equal(j.badge.text, "Unknown");
    assert.deepEqual(j.rows, []);
  }
  assert.ok(!JSON.stringify(licenseSummary({ status: "active", key: "SECRET.KEY", customer: "C", license_id: "I", issued: "2026-01-01T00:00:00Z" }, now)).includes("SECRET"));
});

t("revoked (P4-32): a lock and an activation refusal both say what to do, and it is not the generic sentence", () => {
  assert.equal(licenseLockCode("authentication error: license locked: revoked"), "revoked");
  assert.match(lockMessage("revoked"), /withdrawn/);
  assert.match(lockMessage("revoked"), /new activation key/);
  assert.equal(activateErrorCode("validation error: license: revoked"), "revoked");
  assert.match(activateErrorMessage("validation error: license: revoked"), /withdrawn/);
  const card = licenseSummary({ status: "locked", lock_code: "revoked" }, Date.now());
  assert.deepEqual(card.badge, { text: "Locked", kind: "bad" });
  assert.match(card.note, /withdrawn/);
});

console.log(`license error tests: ${n} groups passed`);
