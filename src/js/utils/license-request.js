/**
 * The license request (P4-20): the text a person copies or saves to send with a request for a key.
 * Plain functions so they run in Node (scripts/test_license_request.mjs). The website validates again; the limits
 * here match what the request form accepts (see docs/OFFLINE_SYNC_PLAN.md section 15).
 */

export const MAX_RESTAURANT_CHARS = 100;
export const MAX_CONTACT_CHARS = 200;

// Same alphabet as the Rust side (`license::machine`): no 0, 1, I, O; groups of four.
const MACHINE_CODE = /^[A-HJ-NP-Z2-9]{4}(-[A-HJ-NP-Z2-9]{4}){3}$/;

function hasControlChars(text) {
  return /[\u0000-\u001F\u007F]/.test(text);
}

/** Collapse inner whitespace runs and trim. */
export function cleanField(text) {
  return typeof text === "string" ? text.replace(/\s+/g, " ").trim() : "";
}

/**
 * First problem with the typed fields as a plain sentence, or null when they are fine.
 * @param {{restaurant: string, contact: string}} fields
 */
export function requestFieldError({ restaurant, contact }) {
  const r = cleanField(restaurant);
  const c = cleanField(contact);
  if (!r) return "Enter the restaurant name.";
  if (r.length > MAX_RESTAURANT_CHARS) return `The restaurant name is too long (limit ${MAX_RESTAURANT_CHARS} characters).`;
  if (!c) return "Enter a phone number or email we can reach you on.";
  if (c.length > MAX_CONTACT_CHARS) return `The contact details are too long (limit ${MAX_CONTACT_CHARS} characters).`;
  if (hasControlChars(restaurant.replace(/\s/g, " ")) || hasControlChars(contact.replace(/\s/g, " "))) {
    return "Remove the special characters from the restaurant name and contact details.";
  }
  return null;
}

export function isMachineCode(text) {
  return typeof text === "string" && MACHINE_CODE.test(text);
}

/**
 * The request as text: one labelled line per fact. Throws an Error with a plain message when a field is
 * missing, too long, or the machine code is not a code this app would produce.
 */
export function buildRequestText({ machineCode, restaurant, contact }) {
  if (!isMachineCode(machineCode)) throw new Error("This computer's code is not available, so a request cannot be made.");
  const problem = requestFieldError({ restaurant, contact });
  if (problem) throw new Error(problem);
  return [
    "NATRA license request",
    `Machine code: ${machineCode}`,
    `Restaurant: ${cleanField(restaurant)}`,
    `Contact: ${cleanField(contact)}`,
    "",
  ].join("\r\n");
}

/** Same rule as the Rust side (`license::pending::valid_id`): 8 to 256 printable ASCII characters, no spaces. */
export function isRequestIdLike(text) {
  return typeof text === "string" && /^[\x21-\x7E]{8,256}$/.test(text);
}

/**
 * Problem with the pasted request id and status token as a sentence, or null when both look right (P4-23).
 * Leading/trailing whitespace is ignored, like the backend does.
 */
export function pastedIdsError(requestId, statusToken) {
  const id = typeof requestId === "string" ? requestId.trim() : "";
  const token = typeof statusToken === "string" ? statusToken.trim() : "";
  if (!id) return "Paste the request ID.";
  if (!isRequestIdLike(id)) return "That request ID does not look right. Copy it again from the website.";
  if (!token) return "Paste the status token.";
  if (!isRequestIdLike(token)) return "That status token does not look right. Copy it again from the website.";
  return null;
}

/** The sentence inside "validation error: license request: invalid: <sentence>", or "" for any other error. */
export function requestInvalidSentence(err) {
  const prefix = "validation error: license request: invalid: ";
  return typeof err === "string" && err.startsWith(prefix) ? err.slice(prefix.length) : "";
}
