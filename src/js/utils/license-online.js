/**
 * Words for the online license request (P4-26). Plain functions so they run in Node
 * (scripts/test_license_online.mjs).
 *
 * The backend rejects the online commands (`request_license`, `check_license_request`) with
 * "validation error: license request: <code>" (Rust: `license::online::OnlineError::code`). Codes:
 * `invalid: <sentence>`, machine_id, offline, timeout, too_big, network, rate_limited, refused, bad_response,
 * storage, no_request.
 *
 * Rule of this screen: a computer that cannot reach the website must never be stuck. Every failure that is
 * about the network says so in plain words and points to the two ways that work without internet: paste the
 * key by hand, or save the request file and send it from another device.
 */

import { lockMessage } from "./license.js";

const PREFIX = "validation error: license request: ";

/** The code inside a "license request" refusal (`""` when the error is something else). Lower-cased, trimmed. */
export function onlineErrorCode(err) {
  if (typeof err !== "string") return "";
  const text = err.trim();
  if (!text.toLowerCase().startsWith(PREFIX)) return "";
  return text.slice(PREFIX.length).trim();
}

const NETWORK_CODES = new Set(["offline", "timeout", "network", "too_big", "bad_response"]);

/** True when the failure is about reaching the website (so the manual ways are the answer). */
export function isNetworkCode(code) {
  return NETWORK_CODES.has(String(code).toLowerCase());
}

const MANUAL = "You can paste the key by hand below, or save the request file and send it from another device.";

const MESSAGES = {
  offline: `No internet connection. ${MANUAL}`,
  timeout: `The license website did not answer in time. Try again in a moment. ${MANUAL}`,
  network: `Couldn't make a secure connection to the license website. ${MANUAL}`,
  too_big: `The license website sent an answer NATRA can't use. Try again later. ${MANUAL}`,
  bad_response: `The license website sent an answer NATRA can't use. Try again later. ${MANUAL}`,
  rate_limited: "Too many tries in a short time. Wait a few minutes, then try again.",
  refused: "The license website did not accept the request. Check the restaurant name and contact details, or contact us.",
  no_request: "No request is waiting on this computer. Send a request first, or paste the request ID and status token below.",
  machine_id: "NATRA could not read this computer's code, so it cannot ask for a key.",
  storage: "The request could not be saved on this computer. Check the app's data folder, then try again.",
};

/**
 * One sentence for a failed online call. `invalid: <sentence>` shows our own sentence; an unknown code and a
 * non-license error still produce something readable (never an empty string).
 */
export function onlineErrorMessage(err) {
  const code = onlineErrorCode(err);
  if (code) {
    const lower = code.toLowerCase();
    if (lower.startsWith("invalid:")) {
      const sentence = code.slice("invalid:".length).trim();
      return sentence || "Check the details you typed.";
    }
    if (MESSAGES[lower]) return MESSAGES[lower];
    return `The request could not be completed (${code}). ${MANUAL}`;
  }
  if (typeof err === "string" && err.trim()) return err.trim();
  return `Couldn't reach the license website. ${MANUAL}`;
}

// ---- "Check approval" outcomes (P4-27) ----

/**
 * What the screen says after `api.license.checkRequest()` resolved (P4-25's `CheckResult`:
 * {status, reason, activated, key_error, activation}). `kind` is one of `activated`, `key_refused`, `pending`,
 * `rejected`, `unknown`. The key itself never reaches the screen; `key_error` is a spec code (bad_signature,
 * wrong_machine, expired, ...) explained with the same sentences as a pasted key.
 * @returns {{kind: string, message: string}}
 */
export function checkOutcome(result) {
  const r = result && typeof result === "object" ? result : {};
  if (r.activated === true) {
    const who = r.activation && r.activation.customer ? ` for ${r.activation.customer}` : "";
    return { kind: "activated", message: `Your request was approved and NATRA is activated${who}.` };
  }
  if (r.status === "approved") {
    const why = r.key_error ? lockMessage(String(r.key_error)) : "";
    return {
      kind: "key_refused",
      message: `The website approved your request, but the key it sent could not be used on this computer.${why ? " " + why : ""} Contact us for a new key.`,
    };
  }
  if (r.status === "pending") {
    return { kind: "pending", message: "Still waiting for approval. This can take a while; check again later." };
  }
  if (r.status === "rejected") {
    const reason = typeof r.reason === "string" ? r.reason.trim() : "";
    return { kind: "rejected", message: `Your request was not approved.${reason ? " Reason: " + reason : ""} Contact us if you think this is a mistake.` };
  }
  return {
    kind: "unknown",
    message: "The license website does not know this request. Check the request ID and status token, or send a new request.",
  };
}
