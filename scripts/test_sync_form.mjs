// Run: node scripts/test_sync_form.mjs
import assert from "node:assert/strict";
import {
  validateConnection, parsePort, connectionArgs, describeTestReport, errorText,
  validateExportPassphrase, MIN_SETUP_PASSPHRASE_LENGTH,
} from "../src/js/utils/sync-form.js";

const good = { host: "db.example.com", port: "5432", dbname: "natra", user: "natra_app", password: "pw" };

// 1. a complete form passes; each missing part names its field
{
  assert.equal(validateConnection(good, false), null);
  assert.equal(validateConnection({ ...good, host: "  " }, false).field, "host");
  assert.equal(validateConnection({ ...good, host: "a b" }, false).field, "host");
  assert.equal(validateConnection({ ...good, port: "" }, false).field, "port");
  assert.equal(validateConnection({ ...good, dbname: "" }, false).field, "dbname");
  assert.equal(validateConnection({ ...good, user: " " }, false).field, "user");
  console.log("ok 1 fields");
}

// 2. password: required only when none is stored
{
  assert.equal(validateConnection({ ...good, password: "" }, false).field, "password");
  assert.equal(validateConnection({ ...good, password: "" }, true), null);
  console.log("ok 2 password");
}

// 3. ports
{
  assert.equal(parsePort("5432"), 5432);
  assert.equal(parsePort(" 1 "), 1);
  assert.equal(parsePort("65535"), 65535);
  for (const bad of ["0", "65536", "-1", "12.5", "abc", "", "1e3", "123456", null, undefined]) {
    assert.equal(parsePort(bad), null, String(bad));
  }
  console.log("ok 3 ports");
}

// 4. what is sent: trimmed text, port as a number, empty password = null, password untouched
{
  const a = connectionArgs({ host: " h ", port: " 6543 ", dbname: " d ", user: " u ", password: "" });
  assert.deepEqual(a, { host: "h", port: 6543, dbname: "d", user: "u", password: null });
  const b = connectionArgs({ ...good, password: " pa ss " });
  assert.equal(b.password, " pa ss ");
  console.log("ok 4 args");
}

// 5. test report wording
{
  const base = { connected: true, schema_version: 25, required_schema_version: 25, schema_ok: true,
                 can_push: true, can_pull: true, ok: true, problems: [], excess_privileges: [] };
  const okR = describeTestReport(base);
  assert.equal(okR.ok, true);
  assert.match(okR.headline, /version 25/);
  assert.equal(okR.details.length, 0);

  const excess = describeTestReport({ ...base, excess_privileges: ["can create tables"] });
  assert.equal(excess.ok, true);
  assert.equal(excess.details.length, 1);

  const bad = describeTestReport({ ...base, ok: false, schema_ok: false, problems: ["The cloud database is at version 20."] });
  assert.equal(bad.ok, false);
  assert.deepEqual(bad.details, ["The cloud database is at version 20."]);

  const noProblems = describeTestReport({ ...base, ok: false, problems: [] });
  assert.equal(noProblems.details.length, 1, "never an empty explanation");

  assert.equal(describeTestReport(null).ok, false);
  assert.equal(describeTestReport({ connected: false }).ok, false);
  console.log("ok 5 report");
}

// 6. error text
{
  assert.equal(errorText("validation error: enter the database password"), "Enter the database password.");
  assert.equal(errorText("could not connect."), "Could not connect.");
  assert.equal(errorText(new Error("boom")), "Boom.");
  assert.equal(errorText(undefined), "Something went wrong.");
  assert.equal(errorText(42, "Nope."), "Nope.");
  // a colon late in a sentence is not a prefix
  assert.equal(errorText("the host said: refused"), "The host said: refused.");
  console.log("ok 6 errors");
}

// 7. export passphrase
{
  assert.equal(MIN_SETUP_PASSPHRASE_LENGTH, 8); // keep in step with Rust
  assert.match(validateExportPassphrase("short", "short"), /at least 8/);
  assert.match(validateExportPassphrase("long-enough", "different"), /do not match/);
  assert.equal(validateExportPassphrase("long-enough", "long-enough"), null);
  // counts characters, not bytes: 4 two-byte letters are still too short
  assert.match(validateExportPassphrase("éééé", "éééé"), /at least 8/);
  assert.equal(validateExportPassphrase("        ", "        "), null, "spaces count; never trimmed");
  console.log("ok 7 passphrase");
}
