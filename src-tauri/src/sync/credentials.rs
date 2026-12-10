//! Where the sync database PASSWORD lives (P3-05).
//!
//! Never in SQLite (`natra.db`), never in a backup, never in the outbox, never returned to
//! the frontend. The real store is the operating system's credential store through the
//! `keyring` crate (Windows Credential Manager); tests use `MemoryPasswordStore`.
//!
//! One password per installation (the shared restaurant database account), so the trait has
//! no key argument. Errors never contain the password.

use crate::errors::{AppError, AppResult};

/// Storage of the single sync database password.
pub trait PasswordStore: Send + Sync {
    /// Save (or replace) the password.
    fn set(&self, password: &str) -> AppResult<()>;
    /// The saved password, `None` when there is none.
    fn get(&self) -> AppResult<Option<String>>;
    /// Remove the password. Removing a missing one is not an error.
    fn delete(&self) -> AppResult<()>;
}

/// Tauri managed state: the store the commands use. Built once in `lib.rs` (`KeyringStore`);
/// the commands only ever see the trait, so tests can pass `MemoryPasswordStore`.
pub struct PasswordStoreState(pub Box<dyn PasswordStore>);

impl PasswordStoreState {
    pub fn keyring() -> Self {
        PasswordStoreState(Box::new(KeyringStore::new()))
    }
}

/// Name shown in the credential manager.
const SERVICE: &str = "NATRA Restaurant";
const ACCOUNT: &str = "sync-database-password";

/// The OS credential store.
pub struct KeyringStore {
    service: String,
    account: String,
}

impl KeyringStore {
    pub fn new() -> Self {
        KeyringStore { service: SERVICE.into(), account: ACCOUNT.into() }
    }

    fn entry(&self) -> AppResult<keyring::Entry> {
        keyring::Entry::new(&self.service, &self.account).map_err(store_error)
    }
}

impl Default for KeyringStore {
    fn default() -> Self {
        Self::new()
    }
}

fn store_error(err: keyring::Error) -> AppError {
    AppError::Sync(format!("the system credential store failed: {err}"))
}

impl PasswordStore for KeyringStore {
    fn set(&self, password: &str) -> AppResult<()> {
        self.entry()?.set_password(password).map_err(store_error)
    }

    fn get(&self) -> AppResult<Option<String>> {
        match self.entry()?.get_password() {
            Ok(password) => Ok(Some(password)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(store_error(e)),
        }
    }

    fn delete(&self) -> AppResult<()> {
        match self.entry()?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(store_error(e)),
        }
    }
}

/// In-memory store for tests (here and in the commands of P3-06..P3-09).
#[cfg(test)]
#[derive(Default)]
pub struct MemoryPasswordStore {
    value: std::sync::Mutex<Option<String>>,
    /// When true every call fails, to test the "store unavailable" paths.
    pub broken: std::sync::atomic::AtomicBool,
}

#[cfg(test)]
impl MemoryPasswordStore {
    fn check(&self) -> AppResult<()> {
        if self.broken.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(AppError::Sync("the system credential store failed: test".into()));
        }
        Ok(())
    }
}

#[cfg(test)]
impl PasswordStore for MemoryPasswordStore {
    fn set(&self, password: &str) -> AppResult<()> {
        self.check()?;
        *self.value.lock().unwrap() = Some(password.to_string());
        Ok(())
    }
    fn get(&self) -> AppResult<Option<String>> {
        self.check()?;
        Ok(self.value.lock().unwrap().clone())
    }
    fn delete(&self) -> AppResult<()> {
        self.check()?;
        *self.value.lock().unwrap() = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_store_round_trips_and_delete_is_idempotent() {
        let store = MemoryPasswordStore::default();
        assert_eq!(store.get().unwrap(), None);
        store.set("one").unwrap();
        store.set("two").unwrap();
        assert_eq!(store.get().unwrap(), Some("two".into()));
        store.delete().unwrap();
        store.delete().unwrap();
        assert_eq!(store.get().unwrap(), None);
    }

    /// MANUAL check on your PC (touches the real Windows Credential Manager, entry
    /// "sync-database-password" of service "NATRA Restaurant"; it overwrites and then
    /// removes it, so do not run it on a PC whose sync is already set up):
    ///   cargo test --lib sync::credentials -- --ignored --nocapture
    #[test]
    #[ignore = "uses the real OS credential store"]
    fn manual_keyring_round_trip() {
        let store = KeyringStore::new();
        store.set("natra-test-password").unwrap();
        assert_eq!(store.get().unwrap(), Some("natra-test-password".into()));
        store.delete().unwrap();
        assert_eq!(store.get().unwrap(), None);
    }
}
