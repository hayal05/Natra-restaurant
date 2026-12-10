/**
 * Helpers for Settings > Sync (P3-33). Plain functions so they run in Node
 * (scripts/test_sync_form.mjs). The backend (`sync::config`, `sync::setup_code`) does the real
 * checks; this only saves a round trip and puts the message next to the right field.
 */

export const MIN_SETUP_PASSPHRASE_LENGTH = 8; // same as `sync::setup_code::validate_passphrase`

/** Length in characters (code points), like Rust's `chars().count()`. */
function charCount(value) {
  return Array.from(value).length;
}

/**
 * First problem with the connection form as `{ field, message }` (`field` is "host", "port",
 * "dbname", "user" or "password"), or `null` when it can be sent.
 * @param {{host: string, port: string, dbname: string, user: string, password: string}} v
 * @param {boolean} hasStoredPassword a password is already in the credential store
 */
export function validateConnection(v, hasStoredPassword) {
  const host = (v.host ?? "").trim();
  if (host === "") return { field: "host", message: "Enter the database host." };
  if (/\s/.test(host)) return { field: "host", message: "The host cannot contain spaces." };
  if (parsePort(v.port) === null) return { field: "port", message: "Enter a port between 1 and 65535." };
  if ((v.dbname ?? "").trim() === "") return { field: "dbname", message: "Enter the database name." };
  if ((v.user ?? "").trim() === "") return { field: "user", message: "Enter the database user." };
  if ((v.password ?? "") === "" && !hasStoredPassword) {
    return { field: "password", message: "Enter the database password." };
  }
  return null;
}

/** The port as an integer 1..65535, or `null`. Only digits are accepted. */
export function parsePort(value) {
  const text = String(value ?? "").trim();
  if (!/^\d{1,5}$/.test(text)) return null;
  const n = Number(text);
  return n >= 1 && n <= 65535 ? n : null;
}

/**
 * The values to send to the backend. The password is trimmed of nothing (a space is a
 * character); an empty box means "keep the stored one" and is sent as `null`.
 */
export function connectionArgs(v) {
  return {
    host: v.host.trim(),
    port: parsePort(v.port),
    dbname: v.dbname.trim(),
    user: v.user.trim(),
    password: v.password === "" ? null : v.password,
  };
}

/**
 * Words for a `ConnectionTestReport` (see `sync::connection_test`).
 * @returns {{ok: boolean, headline: string, details: string[]}}
 */
export function describeTestReport(report) {
  const details = [];
  if (!report || report.connected !== true) {
    return { ok: false, headline: "Could not connect.", details };
  }
  if (report.ok) {
    if (Array.isArray(report.excess_privileges) && report.excess_privileges.length > 0) {
      details.push(
        "This database account can do more than sync needs. A restricted account is safer, ask your administrator."
      );
    }
    return {
      ok: true,
      headline: `Connection works. Cloud database version ${report.schema_version}.`,
      details,
    };
  }
  const problems = Array.isArray(report.problems) ? report.problems : [];
  return {
    ok: false,
    headline: "Connected, but sync cannot work yet.",
    details: problems.length > 0 ? problems : ["The database is not ready for this app."],
  };
}

/** A backend error (a string) or anything else, as one plain sentence. */
export function errorText(err, fallback = "Something went wrong.") {
  const text = typeof err === "string" ? err : err instanceof Error ? err.message : "";
  if (!text) return fallback;
  const rest = text.replace(/^[a-z ]{1,30} error: /i, ""); // drop a "validation error: " style prefix
  const sentence = rest.charAt(0).toUpperCase() + rest.slice(1);
  return sentence.endsWith(".") ? sentence : sentence + ".";
}

/**
 * First problem with the setup-code passphrase boxes, as a message, or `null`.
 * Passphrases are never trimmed.
 */
export function validateExportPassphrase(passphrase, repeat) {
  if (charCount(passphrase) < MIN_SETUP_PASSPHRASE_LENGTH) {
    return `Choose a passphrase of at least ${MIN_SETUP_PASSPHRASE_LENGTH} characters.`;
  }
  if (passphrase !== repeat) return "The two passphrases do not match.";
  return null;
}
