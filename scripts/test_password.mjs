// Run: node scripts/test_password.mjs   (no dependencies)
import assert from "node:assert/strict";
import {
  validatePasswordChange, fieldForBackendError, plainMessage, passwordLength, passwordBytes,
  MIN_NEW_PASSWORD_LENGTH, MAX_PASSWORD_BYTES,
} from "../src/js/utils/password.js";

let n = 0;
const t = (name, fn) => { fn(); n += 1; };

t("limits match the backend", () => {
  assert.equal(MIN_NEW_PASSWORD_LENGTH, 8);
  assert.equal(MAX_PASSWORD_BYTES, 72);
});
t("length counts characters, bytes count UTF-8", () => {
  assert.equal(passwordLength("éééé"), 4);
  assert.equal(passwordBytes("éééé"), 8);
  assert.equal(passwordLength("😀😀"), 2); // code points, not UTF-16 units
  assert.equal(passwordBytes("😀"), 4);
});
t("a good change passes", () => {
  assert.equal(validatePasswordChange("supersecret", "brand-new-pass", "brand-new-pass"), null);
});
t("current password is required first", () => {
  assert.deepEqual(validatePasswordChange("", "brand-new-pass", "brand-new-pass").field, "current");
  assert.equal(validatePasswordChange("", "", "").field, "current");
});
t("new password needs 8 characters (7 refused, 8 ok), counted in characters", () => {
  assert.equal(validatePasswordChange("supersecret", "abcdefg", "abcdefg").field, "new");
  assert.equal(validatePasswordChange("supersecret", "abcdefgh", "abcdefgh"), null);
  assert.equal(validatePasswordChange("supersecret", "éééé", "éééé").field, "new");      // 4 chars, 8 bytes
  assert.equal(validatePasswordChange("supersecret", "éééééééé", "éééééééé"), null);       // 8 chars
});
t("passwords are not trimmed (spaces count)", () => {
  assert.equal(validatePasswordChange("supersecret", "       ", "       ").field, "new");   // 7 spaces
  assert.equal(validatePasswordChange("supersecret", "        ", "        "), null);        // 8 spaces
});
t("72-byte limit: 72 ok, 73 refused", () => {
  assert.equal(validatePasswordChange("supersecret", "y".repeat(72), "y".repeat(72)), null);
  assert.equal(validatePasswordChange("supersecret", "x".repeat(73), "x".repeat(73)).field, "new");
});
t("new must differ from current", () => {
  assert.equal(validatePasswordChange("supersecret", "supersecret", "supersecret").field, "new");
});
t("confirmation must match", () => {
  assert.equal(validatePasswordChange("supersecret", "brand-new-pass", "brand-new-pasS").field, "confirm");
  assert.equal(validatePasswordChange("supersecret", "brand-new-pass", "").field, "confirm");
});
t("backend errors are matched to a field", () => {
  assert.equal(fieldForBackendError("authentication error: current password is incorrect"), "current");
  assert.equal(fieldForBackendError("validation error: new password must be at least 8 characters"), "new");
  assert.equal(fieldForBackendError("validation error: new password must be different from the current one"), "new");
  assert.equal(fieldForBackendError("authentication error: too many failed attempts — try again in 15 minutes"), null);
  assert.equal(fieldForBackendError("authentication error: not logged in"), null);
  assert.equal(fieldForBackendError(undefined), null);
});
t("plainMessage drops the error prefix", () => {
  assert.equal(plainMessage("authentication error: current password is incorrect"), "Current password is incorrect.");
  assert.equal(plainMessage("validation error: new password must be at least 8 characters"), "New password must be at least 8 characters.");
  assert.equal(plainMessage("no prefix here."), "No prefix here.");
  assert.equal(plainMessage(42), "Something went wrong.");
});

console.log(`password tests: ${n} groups passed`);
