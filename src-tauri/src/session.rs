//! Who is logged in right now (P1-84).
//!
//! One `Session` lives in Tauri managed state for the whole run of the app.
//! It is memory only: nothing is written to disk, so closing the app logs
//! everyone out. Later steps fill it in at login (P1-85), check it before
//! every command (P1-86/P1-87) and read the user id from it instead of
//! trusting the frontend (P1-88).

use std::sync::{Mutex, MutexGuard};

use crate::errors::{AppError, AppResult};
use crate::models::{User, UserRole};

/// The exact text of the "not logged in" error. The frontend (P1-92) looks
/// for it to send the person back to the login screen, so do not reword it
/// without changing `src/js` too.
pub const NOT_LOGGED_IN: &str = "not logged in";

/// The logged-in user, as the backend needs to know them. Deliberately
/// holds no password hash and no lockout state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserSession {
    pub user_id: String,
    pub username: String,
    pub full_name: String,
    pub role: UserRole,
}

impl UserSession {
    pub fn from_user(user: &User) -> Self {
        UserSession {
            user_id: user.id.clone(),
            username: user.username.clone(),
            full_name: user.full_name.clone(),
            role: user.role,
        }
    }
}

/// Managed state: `Mutex<Option<UserSession>>`. `None` means nobody is
/// logged in, which is also how the app starts.
#[derive(Default)]
pub struct Session(pub Mutex<Option<UserSession>>);

impl Session {
    pub fn new() -> Self {
        Session::default()
    }

    /// Lock the slot. If another thread panicked while holding it, the
    /// session is dropped (logged out) instead of trusted: failing closed
    /// is the safe direction for an access check.
    fn lock(&self) -> MutexGuard<'_, Option<UserSession>> {
        match self.0.lock() {
            Ok(guard) => guard,
            Err(poisoned) => {
                let mut guard = poisoned.into_inner();
                *guard = None;
                // Clear the flag, or every later lock would wipe a new login too.
                self.0.clear_poison();
                guard
            }
        }
    }

    /// Start a session for `user`, replacing any earlier one.
    pub fn set(&self, user: &User) {
        *self.lock() = Some(UserSession::from_user(user));
    }

    /// End the session. Safe to call when nobody is logged in.
    pub fn clear(&self) {
        *self.lock() = None;
    }

    /// A copy of the current session, or `None` when logged out.
    pub fn current(&self) -> Option<UserSession> {
        self.lock().clone()
    }

    pub fn is_logged_in(&self) -> bool {
        self.lock().is_some()
    }
}

/// The gate every command goes through (P1-87): returns the logged-in user,
/// or `AppError::Auth("not logged in")` when nobody is.
///
/// In a command, take `session: State<Session>` and call
/// `require_session(&session)?`: a `&State<Session>` converts to `&Session`
/// by deref, so the helper does not depend on Tauri and stays unit-testable.
pub fn require_session(session: &Session) -> AppResult<UserSession> {
    session
        .current()
        .ok_or_else(|| AppError::Auth(NOT_LOGGED_IN.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::migrations;
    use crate::services::auth_service;
    use rusqlite::Connection;
    use std::sync::Arc;

    fn admin() -> User {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        migrations::run(&conn).unwrap();
        auth_service::initialize_admin(&mut conn, "admin", "supersecret", "Owner").unwrap()
    }

    #[test]
    fn starts_logged_out() {
        let session = Session::new();
        assert!(session.current().is_none());
        assert!(!session.is_logged_in());
    }

    #[test]
    fn set_stores_the_user_without_secrets_and_clear_removes_it() {
        let user = admin();
        let session = Session::new();
        session.set(&user);
        let current = session.current().expect("logged in");
        assert_eq!(current.user_id, user.id);
        assert_eq!(current.username, "admin");
        assert_eq!(current.full_name, "Owner");
        assert_eq!(current.role, UserRole::Admin);
        assert!(session.is_logged_in());

        session.clear();
        assert!(session.current().is_none());
        session.clear(); // second call is harmless
    }

    #[test]
    fn a_new_login_replaces_the_old_session() {
        let first = admin();
        let mut second = first.clone();
        second.id = "another-user".into();
        second.username = "waiter-lead".into();
        second.role = UserRole::Staff;

        let session = Session::new();
        session.set(&first);
        session.set(&second);
        let current = session.current().unwrap();
        assert_eq!(current.user_id, "another-user");
        assert_eq!(current.role, UserRole::Staff);
    }

    #[test]
    fn a_poisoned_lock_means_logged_out() {
        let session = Arc::new(Session::new());
        session.set(&admin());

        let clone = Arc::clone(&session);
        let _ = std::thread::spawn(move || {
            let _guard = clone.0.lock().unwrap();
            panic!("poison the session lock on purpose");
        })
        .join();

        assert!(session.0.is_poisoned());
        assert!(session.current().is_none(), "must fail closed, not stay logged in");

        // After the reset a fresh login works normally.
        let user = admin();
        session.set(&user);
        assert_eq!(session.current().unwrap().user_id, user.id);
    }

    #[test]
    fn require_session_refuses_when_logged_out() {
        let session = Session::new();
        match require_session(&session) {
            Err(AppError::Auth(msg)) => assert_eq!(msg, NOT_LOGGED_IN),
            other => panic!("expected AppError::Auth, got {other:?}"),
        }
        // What the frontend receives: the Display text of the error.
        let text = require_session(&session).unwrap_err().to_string();
        assert!(text.contains(NOT_LOGGED_IN), "{text}");
    }

    #[test]
    fn require_session_returns_the_logged_in_user() {
        let user = admin();
        let session = Session::new();
        session.set(&user);
        let current = require_session(&session).unwrap();
        assert_eq!(current.user_id, user.id);
        assert_eq!(current.role, UserRole::Admin);
    }

    #[test]
    fn require_session_refuses_again_after_logout() {
        let session = Session::new();
        session.set(&admin());
        assert!(require_session(&session).is_ok());
        session.clear();
        assert!(matches!(require_session(&session), Err(AppError::Auth(_))));
    }
}
