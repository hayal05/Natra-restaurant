/**
 * Change-password form rules (P1-90). Mirrors the backend
 * (`auth_service::change_password`): the backend is the real check, this only
 * saves a round trip and puts the message next to the right field.
 *
 * Passwords are NEVER trimmed: a space is a character.
 */

export const MIN_NEW_PASSWORD_LENGTH = 8;
export const MAX_PASSWORD_BYTES = 72; // bcrypt only uses 72 bytes; the backend refuses longer ones

/** Length in characters (code points), like Rust's `chars().count()`. */
export function passwordLength(value) {
  return Array.from(value).length;
}

/** Length in UTF-8 bytes, like Rust's `str::len()`. */
export function passwordBytes(value) {
  return new TextEncoder().encode(value).length;
}

/**
 * First problem with the form, as `{ field, message }` where `field` is
 * "current", "new" or "confirm", or `null` when everything passes.
 */
export function validatePasswordChange(current, next, confirm) {
  if (current.length === 0) return { field: "current", message: "Enter your current password." };
  if (passwordLength(next) < MIN_NEW_PASSWORD_LENGTH) {
    return { field: "new", message: `New password must be at least ${MIN_NEW_PASSWORD_LENGTH} characters.` };
  }
  if (passwordBytes(next) > MAX_PASSWORD_BYTES) {
    return { field: "new", message: `New password is too long (at most ${MAX_PASSWORD_BYTES} bytes).` };
  }
  if (next === current) return { field: "new", message: "New password must be different from the current one." };
  if (confirm !== next) return { field: "confirm", message: "The two new passwords do not match." };
  return null;
}

/**
 * Which field a backend error belongs to (`"current"`, `"new"`) or `null` when
 * it is not about one field (lockout, deactivated account, not logged in...),
 * which the page shows as a toast. The backend sends e.g.
 * "authentication error: current password is incorrect".
 */
export function fieldForBackendError(message) {
  const text = typeof message === "string" ? message.toLowerCase() : "";
  if (text.includes("current password is incorrect")) return "current";
  if (text.includes("new password")) return "new";
  return null;
}

/** The part of a backend error after the "xxx error: " prefix, for inline display. */
export function plainMessage(message) {
  const text = typeof message === "string" ? message : "Something went wrong.";
  const i = text.indexOf(": ");
  const rest = i >= 0 ? text.slice(i + 2) : text;
  return rest.charAt(0).toUpperCase() + rest.slice(1) + (rest.endsWith(".") ? "" : ".");
}
