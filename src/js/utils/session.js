/**
 * Recognise the backend's "not logged in" error (P1-92).
 * Rust: `session::NOT_LOGGED_IN` = "not logged in", sent as
 * "authentication error: not logged in". Keep the two in step.
 */
export const NOT_LOGGED_IN_TEXT = "not logged in";

export function isNotLoggedIn(err) {
  if (typeof err !== "string") return false;
  const text = err.trim().toLowerCase();
  return text === NOT_LOGGED_IN_TEXT || text === `authentication error: ${NOT_LOGGED_IN_TEXT}`;
}
