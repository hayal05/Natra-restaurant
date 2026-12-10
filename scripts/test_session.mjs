// Run: node scripts/test_session.mjs   (no dependencies)
import assert from "node:assert/strict";
import { isNotLoggedIn, NOT_LOGGED_IN_TEXT } from "../src/js/utils/session.js";

let n = 0;
const t = (name, fn) => { fn(); n += 1; };

t("the exact backend text is recognised", () => {
  assert.equal(NOT_LOGGED_IN_TEXT, "not logged in");
  assert.equal(isNotLoggedIn("authentication error: not logged in"), true);
  assert.equal(isNotLoggedIn("not logged in"), true);
  assert.equal(isNotLoggedIn("  Authentication error: Not logged in \n"), true);
});
t("other errors are not", () => {
  for (const e of [
    "authentication error: invalid username or password",
    "authentication error: current password is incorrect",
    "authentication error: too many failed attempts — try again in 15 minutes",
    "validation error: you are not logged in to the cloud", // must not match loosely
    "", null, undefined, 42, { message: "not logged in" },
  ]) assert.equal(isNotLoggedIn(e), false, String(e));
});

console.log(`session tests: ${n} groups passed`);
