/**
 * Recognise the backend's license errors and explain lock codes (P4-16).
 * Rust: `license::gate::LICENSE_REQUIRED` = "license required" and `LICENSE_LOCKED_PREFIX` = "license locked: ",
 * both sent as "authentication error: <text>". Keep the two in step (see the note in gate.rs).
 */
export const LICENSE_REQUIRED_TEXT = "license required";
export const LICENSE_LOCKED_PREFIX = "license locked: ";

function stripAuthPrefix(err) {
  if (typeof err !== "string") return null;
  let text = err.trim().toLowerCase();
  if (text.startsWith("authentication error:")) text = text.slice("authentication error:".length).trim();
  return text;
}

/** True when the backend refused because the app has no valid license (none yet, or locked). */
export function isLicenseProblem(err) {
  const text = stripAuthPrefix(err);
  if (text === null) return false;
  return text === LICENSE_REQUIRED_TEXT || (text.startsWith(LICENSE_LOCKED_PREFIX) && lockCodeOf(text) !== "");
}

function lockCodeOf(text) {
  return text.slice(LICENSE_LOCKED_PREFIX.length).trim();
}

/** The lock code inside "license locked: <code>" ("" when the error is not that). */
export function licenseLockCode(err) {
  const text = stripAuthPrefix(err);
  if (text === null || !text.startsWith(LICENSE_LOCKED_PREFIX)) return "";
  return lockCodeOf(text);
}

const LOCK_MESSAGES = {
  malformed: "The license key is damaged or incomplete. Paste the whole key again.",
  unknown_kid: "This key was made with a signing key this version of NATRA does not know. Update NATRA or ask for a new key.",
  unsupported_version: "This key uses a newer format than this version of NATRA understands. Update NATRA.",
  bad_signature: "The license key is not genuine, or it was changed after it was issued.",
  invalid_field: "The license key contains invalid data. Ask for a new key.",
  wrong_machine: "This license key was issued for a different computer.",
  expired: "This license has expired. Ask for a renewal key.",
  clock_rolled_back: "The computer's clock is earlier than a time it was already seen at. Set the correct date and time.",
  machine_id: "NATRA could not read this computer's identity, so it cannot check the license.",
  storage: "The license file could not be read or written. Check the app's data folder.",
  damaged: "The saved license file is damaged. Activate again with your key.",
  state: "The license state could not be read. Restart NATRA.",
  revoked: "This license was withdrawn by the supplier. Ask for a new activation key.",
};

/** A plain sentence for a lock code; unknown codes get a generic sentence that still shows the code. */
export function lockMessage(code) {
  if (!code) return "A license is required to use NATRA on this computer.";
  return LOCK_MESSAGES[code] ?? `The license is not valid on this computer (${code}).`;
}

const ACTIVATE_PREFIX = "validation error: license: ";

/**
 * The code inside an `activate` refusal ("validation error: license: <code>", P4-15), or "" when the text is
 * something else (e.g. the bridge is missing). Codes: malformed, unknown_kid, unsupported_version,
 * bad_signature, invalid_field, wrong_machine, expired, clock_rolled_back, machine_id, storage.
 */
export function activateErrorCode(err) {
  if (typeof err !== "string") return "";
  const text = err.trim().toLowerCase();
  if (!text.startsWith(ACTIVATE_PREFIX)) return "";
  return text.slice(ACTIVATE_PREFIX.length).trim();
}

/** The sentence shown under the key field after a refused activation. */
export function activateErrorMessage(err) {
  const code = activateErrorCode(err);
  if (code) return lockMessage(code);
  return typeof err === "string" && err ? err : "Couldn't activate. Try again.";
}

/** Light check before calling the backend: something was pasted. The backend does the real verification. */
export function keyLooksPasted(text) {
  return typeof text === "string" && text.replace(/\s+/g, "").length > 0;
}

const DAY_MS = 86400000;
const EXPIRY_WARN_DAYS = 30;

/** 'YYYY-MM-DDTHH:MM:SSZ' (what `activation_status` returns) -> 'YYYY-MM-DD' (UTC); anything else -> "". */
export function licenseDate(text) {
  if (typeof text !== "string") return "";
  const m = /^(\d{4}-\d{2}-\d{2})T\d{2}:\d{2}:\d{2}Z$/.exec(text.trim());
  return m ? m[1] : "";
}

/**
 * Expiry line for the Settings -> License card (P4-31). `expires` is the LAST valid second (spec: no grace
 * period), `nowMs` is injected so tests are exact. Returns {text, kind}: kind "ok" | "soon" (<= 30 days) | "expired".
 * No expiry = perpetual.
 */
export function expiryInfo(expires, nowMs) {
  if (expires === null || expires === undefined || expires === "") return { text: "Never (perpetual license)", kind: "ok" };
  const date = licenseDate(expires);
  const end = Date.parse(expires);
  if (!date || Number.isNaN(end) || !Number.isFinite(nowMs)) return { text: "Unknown", kind: "ok" };
  if (end < nowMs) return { text: `${date} (expired)`, kind: "expired" };
  const days = Math.max(1, Math.ceil((end - nowMs) / DAY_MS));
  if (days <= EXPIRY_WARN_DAYS) return { text: `${date} (${days === 1 ? "1 day left" : `${days} days left`})`, kind: "soon" };
  return { text: date, kind: "ok" };
}

/**
 * What the License card shows for an `activation_status` result: {badge: {text, kind}, rows: [{label, value}], note}.
 * `badge.kind` is "ok" | "warn" | "bad" | "none" (the page maps it to a badge colour). Facts (customer, license id,
 * dates) appear only for an active license: the backend sends none otherwise. The key itself is never part of it.
 */
export function licenseSummary(status, nowMs) {
  const s = status && typeof status === "object" ? status : {};
  if (s.status === "active") {
    const exp = expiryInfo(s.expires, nowMs);
    const rows = [
      { label: "Licensed to", value: s.customer || "-" },
      { label: "License ID", value: s.license_id || "-" },
      { label: "Issued", value: licenseDate(s.issued) || "-" },
      { label: "Expires", value: exp.text },
    ];
    const badge = exp.kind === "expired" ? { text: "Expired", kind: "bad" }
      : exp.kind === "soon" ? { text: "Active - expires soon", kind: "warn" }
      : { text: "Active", kind: "ok" };
    const note = exp.kind === "soon" ? "Ask for a renewal key before this date so NATRA keeps working." : "";
    return { badge, rows, note };
  }
  if (s.status === "locked") {
    return { badge: { text: "Locked", kind: "bad" }, rows: [], note: lockMessage(s.lock_code || "") };
  }
  if (s.status === "no_key") {
    return { badge: { text: "Not activated", kind: "none" }, rows: [], note: lockMessage("") };
  }
  return { badge: { text: "Unknown", kind: "none" }, rows: [], note: "The license status could not be read." };
}
