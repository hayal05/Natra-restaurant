//! The saved sync connection of THIS device (P3-05).
//!
//! Non-secret fields (host, port, database, user) live in `settings.sync_*` (migration 035);
//! the password lives in the credential store (`credentials::PasswordStore`) and nowhere else.
//! All of it is per-device: nothing here is queued or synced (`record.rs` drops `sync_*`).
//!
//! TLS is always verified, so there is no ssl-mode field (see migration 035). The CA
//! certificate is imported separately (`import_ca`, P3-10).
//!
//! `save`, `load` and `clear` are the storage layer under the commands `save_sync_config`
//! (P3-06), `sync_config_status` (P3-09) and `clear_sync_config` (P3-08); the commands add the
//! session check and the `sync_enabled` switch.

use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use crate::errors::{AppError, AppResult};

use super::credentials::PasswordStore;
use super::postgres::ConnectParams;

/// The non-secret part of the connection. Safe to send to the frontend.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncConfig {
    pub host: String,
    pub port: u16,
    pub dbname: String,
    pub user: String,
}

/// Shared rules for host / port / database / user (also used by `postgres::build_pg_config`).
pub(crate) fn validate_endpoint(host: &str, port: u16, dbname: &str, user: &str) -> AppResult<()> {
    let host = host.trim();
    if host.is_empty() {
        return Err(AppError::Validation("the database host is required".into()));
    }
    // A host with '/' would be read as the directory of a unix socket instead of a server name.
    if host.chars().any(|c| c.is_whitespace() || c == '/' || c == '\\') {
        return Err(AppError::Validation("the database host is not a valid host name".into()));
    }
    if port == 0 {
        return Err(AppError::Validation("the database port must be between 1 and 65535".into()));
    }
    if dbname.trim().is_empty() {
        return Err(AppError::Validation("the database name is required".into()));
    }
    if user.trim().is_empty() {
        return Err(AppError::Validation("the database user is required".into()));
    }
    Ok(())
}

impl SyncConfig {
    /// Trimmed copy, or a validation error.
    fn normalized(&self) -> AppResult<SyncConfig> {
        validate_endpoint(&self.host, self.port, &self.dbname, &self.user)?;
        Ok(SyncConfig {
            host: self.host.trim().to_string(),
            port: self.port,
            dbname: self.dbname.trim().to_string(),
            user: self.user.trim().to_string(),
        })
    }
}

/// File name of the imported CA certificate inside the app data folder. `import_ca` (P3-10)
/// writes it; the connection test (P3-07) and the sync loop only read it.
pub const CA_FILE_NAME: &str = "sync-ca.pem";

/// The imported CA certificate bytes. Checked to be a usable certificate file, so a damaged
/// file is reported here with a clear message instead of deep inside the TLS setup.
pub fn load_ca(app_data_dir: &std::path::Path) -> AppResult<Vec<u8>> {
    let path = app_data_dir.join(CA_FILE_NAME);
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(AppError::Validation(
                "No CA certificate has been imported yet. Import the database's CA certificate in Settings > Sync first."
                    .into(),
            ))
        }
        Err(e) => return Err(AppError::Internal(format!("could not read the CA certificate: {e}"))),
    };
    super::postgres::parse_ca_certificates(&bytes)?;
    Ok(bytes)
}

/// Largest CA file accepted. A CA certificate (or a short chain) is a few KB; anything bigger
/// is the wrong file.
pub const MAX_CA_FILE_BYTES: usize = 64 * 1024;

/// Result of an import. Never contains the certificate text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CaImport {
    /// How many certificates were stored (a chain has several).
    pub certificates: usize,
    /// Size of the stored PEM file in bytes.
    pub stored_bytes: usize,
}

/// PEM text for the given DER certificates (64-column base64 lines).
fn certificates_to_pem(certs: &[rustls::pki_types::CertificateDer<'static>]) -> String {
    use base64::engine::general_purpose::STANDARD;
    use base64::Engine;
    let mut out = String::new();
    for cert in certs {
        let b64 = STANDARD.encode(cert.as_ref());
        out.push_str("-----BEGIN CERTIFICATE-----\n");
        for line in b64.as_bytes().chunks(64) {
            // base64 output is ASCII, so every chunk is valid UTF-8.
            out.push_str(std::str::from_utf8(line).unwrap_or_default());
            out.push('\n');
        }
        out.push_str("-----END CERTIFICATE-----\n");
    }
    out
}

/// Import the database's CA certificate (P3-10): `bytes` is the content of the file the person
/// picked (PEM with one or more certificates, or one DER certificate).
///
/// The file is checked with the same parser the TLS setup uses, so only a usable certificate
/// can be stored; a file with a private key, an empty or oversized file and garbage are
/// refused and the existing CA file stays untouched. What is stored is a clean PEM made of the
/// certificates only (DER is converted, other blocks and text are dropped), written to a
/// temporary file and renamed into place, so a crash never leaves a half-written CA. Replaces
/// a previously imported CA. Nothing is queued or synced (per-device).
pub fn import_ca(app_data_dir: &std::path::Path, bytes: &[u8]) -> AppResult<CaImport> {
    if bytes.len() > MAX_CA_FILE_BYTES {
        return Err(AppError::Validation(format!(
            "the file is too big to be a CA certificate (limit {} KB)",
            MAX_CA_FILE_BYTES / 1024
        )));
    }
    let certs = super::postgres::parse_ca_certificates(bytes)?;
    let pem = certificates_to_pem(&certs);

    std::fs::create_dir_all(app_data_dir)
        .map_err(|e| AppError::Internal(format!("could not create the app data folder: {e}")))?;
    let target = app_data_dir.join(CA_FILE_NAME);
    let temp = app_data_dir.join(format!("{CA_FILE_NAME}.tmp"));
    let write = std::fs::write(&temp, pem.as_bytes()).and_then(|_| std::fs::rename(&temp, &target));
    if let Err(e) = write {
        let _ = std::fs::remove_file(&temp);
        return Err(AppError::Internal(format!("could not store the CA certificate: {e}")));
    }
    Ok(CaImport { certificates: certs.len(), stored_bytes: pem.len() })
}

/// The saved connection, or `None` when none is configured.
pub fn load(conn: &Connection) -> AppResult<Option<SyncConfig>> {
    let (host, port, dbname, user): (Option<String>, Option<i64>, Option<String>, Option<String>) =
        conn.query_row(
            "SELECT sync_host, sync_port, sync_dbname, sync_user FROM settings WHERE id = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
    match (host, port, dbname, user) {
        (None, None, None, None) => Ok(None),
        (Some(host), Some(port), Some(dbname), Some(user)) => {
            let port = u16::try_from(port)
                .map_err(|_| AppError::Internal(format!("the saved sync port {port} is out of range")))?;
            Ok(Some(SyncConfig { host, port, dbname, user }))
        }
        _ => Err(AppError::Internal("the saved sync connection is incomplete".into())),
    }
}

/// Save the connection and its password.
///
/// `password`: `Some` stores (replaces) it; `None` keeps the stored one, so the person can
/// change the host without typing it again (an error if there is none). The fields are
/// validated BEFORE anything is written. The password goes to the store first: if the store
/// fails, the saved fields are untouched.
pub fn save(
    conn: &Connection,
    store: &dyn PasswordStore,
    config: &SyncConfig,
    password: Option<&str>,
) -> AppResult<SyncConfig> {
    let config = config.normalized()?;
    match password {
        Some("") => return Err(AppError::Validation("the database password is required".into())),
        Some(p) => store.set(p)?,
        None => {
            if store.get()?.is_none() {
                return Err(AppError::Validation("the database password is required".into()));
            }
        }
    }
    // Per-device columns: no `updated_at` change and nothing queued (it must not win a sync conflict).
    conn.execute(
        "UPDATE settings SET sync_host = ?1, sync_port = ?2, sync_dbname = ?3, sync_user = ?4 WHERE id = 1",
        rusqlite::params![config.host, config.port, config.dbname, config.user],
    )?;
    Ok(config)
}

/// Forget the connection: the password first (a lingering secret is the worse failure), then
/// the fields. Does nothing when nothing is saved. `sync_enabled` is the caller's business.
pub fn clear(conn: &Connection, store: &dyn PasswordStore) -> AppResult<()> {
    store.delete()?;
    conn.execute(
        "UPDATE settings SET sync_host = NULL, sync_port = NULL, sync_dbname = NULL, sync_user = NULL WHERE id = 1",
        [],
    )?;
    Ok(())
}

/// "Clear" of the Sync screen (P3-08): forget the password and the connection AND switch sync
/// off, because sync without a connection can do nothing. The password is removed first; if the
/// credential store fails nothing else changes (sync stays as it was and the person sees the
/// error). The fields and the switch are then cleared in ONE statement. Safe to repeat.
/// The imported CA certificate stays (it belongs to the server, not to the login).
pub fn clear_and_disable(conn: &Connection, store: &dyn PasswordStore) -> AppResult<crate::models::Settings> {
    store.delete()?;
    conn.execute(
        "UPDATE settings SET sync_host = NULL, sync_port = NULL, sync_dbname = NULL, sync_user = NULL, \
         sync_enabled = 0 WHERE id = 1",
        [],
    )?;
    crate::services::settings_service::get_settings(conn)
}

/// State of the imported CA certificate file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CaState {
    /// Nothing imported yet.
    Missing,
    /// A usable certificate file is in place.
    Ready,
    /// A file exists but is not a usable certificate (re-import it).
    Invalid,
}

/// What the Sync screen needs to draw itself. Contains NO secret: the password is reported
/// only as "there is one" (`has_password`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SyncConfigStatus {
    pub sync_enabled: bool,
    /// Host, port, database, user; `None` until saved.
    pub config: Option<SyncConfig>,
    /// A password is in the system credential store.
    pub has_password: bool,
    pub ca: CaState,
    /// Set when the credential store could not be read (then `has_password` is false).
    pub credential_store_error: Option<String>,
    /// Connection saved + password stored + CA ready: a connection test or sync can start.
    pub ready: bool,
}

/// Collect the status. A broken credential store does not fail the call; it is reported in
/// `credential_store_error`. A damaged settings row is still an error.
pub fn status(
    conn: &Connection,
    store: &dyn PasswordStore,
    app_data_dir: &std::path::Path,
) -> AppResult<SyncConfigStatus> {
    let sync_enabled = crate::services::settings_service::get_settings(conn)?.sync_enabled;
    let config = load(conn)?;
    let (has_password, credential_store_error) = match store.get() {
        Ok(p) => (p.is_some(), None),
        Err(e) => (false, Some(e.to_string())),
    };
    let ca = match load_ca(app_data_dir) {
        Ok(_) => CaState::Ready,
        Err(AppError::Validation(m)) if m.starts_with("No CA certificate") => CaState::Missing,
        Err(_) => CaState::Invalid,
    };
    let ready = config.is_some() && has_password && ca == CaState::Ready;
    Ok(SyncConfigStatus { sync_enabled, config, has_password, ca, credential_store_error, ready })
}

/// Everything `PostgresTransport::connect` needs, or `None` when no connection is saved.
/// A saved connection whose password is gone from the credential store is an error with a
/// message the person can act on.
pub fn connect_params(conn: &Connection, store: &dyn PasswordStore) -> AppResult<Option<ConnectParams>> {
    let Some(config) = load(conn)? else { return Ok(None) };
    let password = store.get()?.ok_or_else(|| {
        AppError::Sync(
            "the sync password is missing from the system credential store; enter it again in Settings > Sync"
                .into(),
        )
    })?;
    Ok(Some(ConnectParams {
        host: config.host,
        port: config.port,
        dbname: config.dbname,
        user: config.user,
        password,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::migrations;
    use crate::sync::credentials::MemoryPasswordStore;
    use std::sync::atomic::Ordering;

    const PASSWORD: &str = "pw-Zx9!very-secret-4711";
    /// Throwaway self-signed CA made only for tests; it protects nothing.
    const TEST_CA_PEM: &str = "-----BEGIN CERTIFICATE-----\nMIIBmDCCAT2gAwIBAgIUdfnLyBcViU1UVEht6OPi8pZ8l8MwCgYIKoZIzj0EAwIw\nGDEWMBQGA1UEAwwNTmF0cmEgVGVzdCBDQTAgFw0yNjEyMDkwNzEwMDdaGA8yMTI2\nMTExNTA3MTAwN1owGDEWMBQGA1UEAwwNTmF0cmEgVGVzdCBDQTBZMBMGByqGSM49\nAgEGCCqGSM49AwEHA0IABAmQYzYpDoYLR+19OxPl+tH8U8SQ7JGwI5cxmaSnKrFd\nvn5nxG7mceAfda0Jh3sE/MNot+dah/JQmIWA/gf2KeWjYzBhMB0GA1UdDgQWBBQn\nSXFc+a4DuFNyIl1UOOn9rpqElDAfBgNVHSMEGDAWgBQnSXFc+a4DuFNyIl1UOOn9\nrpqElDAPBgNVHRMBAf8EBTADAQH/MA4GA1UdDwEB/wQEAwIBBjAKBggqhkjOPQQD\nAgNJADBGAiEAxU6lFO0GqHxWmGV5O9nadmHYjwELrml3YShqXmyssykCIQCttb++\nz9SN/gpdI+AUBmJa2jdH+WamBXP+oeqS9ZRemg==\n-----END CERTIFICATE-----\n";

    fn db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        migrations::run(&conn).unwrap();
        conn
    }

    fn cfg() -> SyncConfig {
        SyncConfig { host: "db.example.com".into(), port: 5432, dbname: "natra".into(), user: "natra_app".into() }
    }

    #[test]
    fn nothing_is_configured_on_a_fresh_database() {
        let conn = db();
        let store = MemoryPasswordStore::default();
        assert_eq!(load(&conn).unwrap(), None);
        assert!(connect_params(&conn, &store).unwrap().is_none());
    }

    #[test]
    fn save_then_load_round_trips_and_trims() {
        let conn = db();
        let store = MemoryPasswordStore::default();
        let messy = SyncConfig { host: "  db.example.com ".into(), user: " natra_app ".into(), ..cfg() };
        let saved = save(&conn, &store, &messy, Some(PASSWORD)).unwrap();
        assert_eq!(saved, cfg());
        assert_eq!(load(&conn).unwrap(), Some(cfg()));
        assert_eq!(store.get().unwrap().as_deref(), Some(PASSWORD));
    }

    #[test]
    fn connect_params_combine_the_fields_and_the_stored_password() {
        let conn = db();
        let store = MemoryPasswordStore::default();
        save(&conn, &store, &cfg(), Some(PASSWORD)).unwrap();
        let p = connect_params(&conn, &store).unwrap().unwrap();
        assert_eq!((p.host.as_str(), p.port, p.dbname.as_str(), p.user.as_str()), ("db.example.com", 5432, "natra", "natra_app"));
        assert_eq!(p.password, PASSWORD);
    }

    #[test]
    fn a_missing_stored_password_is_a_clear_error() {
        let conn = db();
        let store = MemoryPasswordStore::default();
        save(&conn, &store, &cfg(), Some(PASSWORD)).unwrap();
        store.delete().unwrap();
        match connect_params(&conn, &store) {
            Err(AppError::Sync(m)) => assert!(m.contains("credential store"), "{m}"),
            other => panic!("expected a sync error, got {other:?}"),
        }
    }

    #[test]
    fn saving_without_a_password_keeps_the_stored_one() {
        let conn = db();
        let store = MemoryPasswordStore::default();
        save(&conn, &store, &cfg(), Some(PASSWORD)).unwrap();
        let moved = SyncConfig { host: "other.example.com".into(), ..cfg() };
        save(&conn, &store, &moved, None).unwrap();
        assert_eq!(load(&conn).unwrap().unwrap().host, "other.example.com");
        assert_eq!(store.get().unwrap().as_deref(), Some(PASSWORD));
    }

    #[test]
    fn saving_without_any_password_is_refused_and_writes_nothing() {
        let conn = db();
        let store = MemoryPasswordStore::default();
        assert!(matches!(save(&conn, &store, &cfg(), None), Err(AppError::Validation(_))));
        assert!(matches!(save(&conn, &store, &cfg(), Some("")), Err(AppError::Validation(_))));
        assert_eq!(load(&conn).unwrap(), None);
        assert_eq!(store.get().unwrap(), None);
    }

    #[test]
    fn invalid_fields_are_refused_before_the_store_or_the_row_is_touched() {
        let conn = db();
        let store = MemoryPasswordStore::default();
        save(&conn, &store, &cfg(), Some("old-password")).unwrap();
        for bad in [
            SyncConfig { host: "".into(), ..cfg() },
            SyncConfig { host: "a/b".into(), ..cfg() },
            SyncConfig { host: "a b".into(), ..cfg() },
            SyncConfig { port: 0, ..cfg() },
            SyncConfig { dbname: " ".into(), ..cfg() },
            SyncConfig { user: "".into(), ..cfg() },
        ] {
            assert!(matches!(save(&conn, &store, &bad, Some("new-password")), Err(AppError::Validation(_))), "{bad:?}");
        }
        assert_eq!(load(&conn).unwrap(), Some(cfg()));
        assert_eq!(store.get().unwrap().as_deref(), Some("old-password"));
    }

    #[test]
    fn a_failing_store_leaves_the_saved_fields_untouched() {
        let conn = db();
        let store = MemoryPasswordStore::default();
        save(&conn, &store, &cfg(), Some(PASSWORD)).unwrap();
        store.broken.store(true, Ordering::SeqCst);
        let moved = SyncConfig { host: "other.example.com".into(), ..cfg() };
        assert!(save(&conn, &store, &moved, Some("another")).is_err());
        assert!(save(&conn, &store, &moved, None).is_err());
        assert_eq!(load(&conn).unwrap(), Some(cfg()));
    }

    #[test]
    fn the_password_is_nowhere_in_the_database_file() {
        let conn = db();
        let store = MemoryPasswordStore::default();
        save(&conn, &store, &cfg(), Some(PASSWORD)).unwrap();
        crate::services::settings_service::enable_sync(&conn).unwrap();

        // Write a complete copy of the database and search its bytes (tables, free pages, all).
        let path = std::env::temp_dir().join(format!("natra-pw-check-{}.db", crate::ids::new_id()));
        conn.execute("VACUUM INTO ?1", [path.to_string_lossy().as_ref()]).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        let needle = PASSWORD.as_bytes();
        assert!(!bytes.windows(needle.len()).any(|w| w == needle), "the password was written into the database");
        // ...while the non-secret fields are there, so the search itself works.
        let host = b"db.example.com";
        assert!(bytes.windows(host.len()).any(|w| w == host));
    }

    #[test]
    fn saving_changes_neither_updated_at_nor_the_outbox() {
        let conn = db();
        let store = MemoryPasswordStore::default();
        let before: String = conn.query_row("SELECT updated_at FROM settings WHERE id = 1", [], |r| r.get(0)).unwrap();
        save(&conn, &store, &cfg(), Some(PASSWORD)).unwrap();
        clear(&conn, &store).unwrap();
        let after: String = conn.query_row("SELECT updated_at FROM settings WHERE id = 1", [], |r| r.get(0)).unwrap();
        assert_eq!(before, after);
        assert!(crate::sync::queue::pending(&conn, 100).unwrap().is_empty());
    }

    #[test]
    fn clear_removes_fields_and_password_and_is_idempotent() {
        let conn = db();
        let store = MemoryPasswordStore::default();
        save(&conn, &store, &cfg(), Some(PASSWORD)).unwrap();
        clear(&conn, &store).unwrap();
        assert_eq!(load(&conn).unwrap(), None);
        assert_eq!(store.get().unwrap(), None);
        clear(&conn, &store).unwrap();
    }

    #[test]
    fn clear_and_disable_removes_password_and_fields_and_switches_sync_off() {
        let conn = db();
        let store = MemoryPasswordStore::default();
        crate::services::settings_service::update_general(&conn, "NATRA Grill", "ETB").unwrap();
        save(&conn, &store, &cfg(), Some(PASSWORD)).unwrap();
        crate::services::settings_service::enable_sync(&conn).unwrap();
        let queued_before = crate::sync::queue::pending(&conn, 100).unwrap().len();

        let settings = clear_and_disable(&conn, &store).unwrap();
        assert!(!settings.sync_enabled);
        assert_eq!(settings.restaurant_name, "NATRA Grill", "other settings are untouched");
        assert_eq!(load(&conn).unwrap(), None);
        assert_eq!(store.get().unwrap(), None, "the credential must be gone");
        assert!(connect_params(&conn, &store).unwrap().is_none());
        assert_eq!(crate::sync::queue::pending(&conn, 100).unwrap().len(), queued_before, "nothing is queued");
    }

    #[test]
    fn clear_and_disable_is_safe_on_an_unconfigured_device() {
        let conn = db();
        let store = MemoryPasswordStore::default();
        let settings = clear_and_disable(&conn, &store).unwrap();
        assert!(!settings.sync_enabled);
        clear_and_disable(&conn, &store).unwrap();
    }

    #[test]
    fn clear_and_disable_changes_nothing_when_the_store_fails() {
        let conn = db();
        let store = MemoryPasswordStore::default();
        save(&conn, &store, &cfg(), Some(PASSWORD)).unwrap();
        crate::services::settings_service::enable_sync(&conn).unwrap();
        store.broken.store(true, Ordering::SeqCst);
        assert!(clear_and_disable(&conn, &store).is_err());
        assert_eq!(load(&conn).unwrap(), Some(cfg()));
        assert!(crate::services::settings_service::get_settings(&conn).unwrap().sync_enabled);
        store.broken.store(false, Ordering::SeqCst);
        assert_eq!(store.get().unwrap().as_deref(), Some(PASSWORD));
    }

    #[test]
    fn a_failing_store_keeps_everything_when_clearing() {
        let conn = db();
        let store = MemoryPasswordStore::default();
        save(&conn, &store, &cfg(), Some(PASSWORD)).unwrap();
        store.broken.store(true, Ordering::SeqCst);
        assert!(clear(&conn, &store).is_err());
        assert_eq!(load(&conn).unwrap(), Some(cfg()));
    }

    #[test]
    fn the_database_itself_refuses_an_out_of_range_port() {
        let conn = db();
        for bad in [0, 65536, -1] {
            assert!(conn.execute("UPDATE settings SET sync_port = ?1 WHERE id = 1", [bad]).is_err(), "{bad}");
        }
        assert!(conn.execute("UPDATE settings SET sync_port = 6543 WHERE id = 1", []).is_ok());
    }

    #[test]
    fn saving_never_switches_sync_on_or_off() {
        let conn = db();
        let store = MemoryPasswordStore::default();
        save(&conn, &store, &cfg(), Some(PASSWORD)).unwrap();
        assert!(!crate::services::settings_service::get_settings(&conn).unwrap().sync_enabled);
        crate::services::settings_service::enable_sync(&conn).unwrap();
        save(&conn, &store, &SyncConfig { port: 6543, ..cfg() }, None).unwrap();
        assert!(crate::services::settings_service::get_settings(&conn).unwrap().sync_enabled);
        assert_eq!(load(&conn).unwrap().unwrap().port, 6543);
    }

    #[test]
    fn a_second_save_replaces_the_password() {
        let conn = db();
        let store = MemoryPasswordStore::default();
        save(&conn, &store, &cfg(), Some("first-password")).unwrap();
        save(&conn, &store, &cfg(), Some("second-password")).unwrap();
        assert_eq!(connect_params(&conn, &store).unwrap().unwrap().password, "second-password");
    }

    fn temp_dir() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("natra-ca-{}", crate::ids::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn load_ca_reports_a_missing_file_in_plain_words() {
        let dir = temp_dir();
        match load_ca(&dir) {
            Err(AppError::Validation(m)) => assert!(m.contains("No CA certificate"), "{m}"),
            other => panic!("expected a validation error, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_ca_refuses_a_damaged_file_and_returns_a_good_one() {
        let dir = temp_dir();
        std::fs::write(dir.join(CA_FILE_NAME), b"not a certificate").unwrap();
        assert!(matches!(load_ca(&dir), Err(AppError::Validation(_))));
        let pem = TEST_CA_PEM;
        std::fs::write(dir.join(CA_FILE_NAME), pem).unwrap();
        assert_eq!(load_ca(&dir).unwrap(), pem.as_bytes());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn status_of_a_fresh_device_says_nothing_is_set_up() {
        let conn = db();
        let store = MemoryPasswordStore::default();
        let dir = temp_dir();
        let s = status(&conn, &store, &dir).unwrap();
        assert_eq!(
            s,
            SyncConfigStatus {
                sync_enabled: false,
                config: None,
                has_password: false,
                ca: CaState::Missing,
                credential_store_error: None,
                ready: false
            }
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn status_becomes_ready_only_with_connection_password_and_ca() {
        let conn = db();
        let store = MemoryPasswordStore::default();
        let dir = temp_dir();

        save(&conn, &store, &cfg(), Some(PASSWORD)).unwrap();
        let s = status(&conn, &store, &dir).unwrap();
        assert!(s.config.is_some() && s.has_password && s.ca == CaState::Missing && !s.ready);

        std::fs::write(dir.join(CA_FILE_NAME), b"garbage").unwrap();
        assert_eq!(status(&conn, &store, &dir).unwrap().ca, CaState::Invalid);

        std::fs::write(dir.join(CA_FILE_NAME), TEST_CA_PEM).unwrap();
        let s = status(&conn, &store, &dir).unwrap();
        assert_eq!(s.ca, CaState::Ready);
        assert!(s.ready);

        store.delete().unwrap();
        let s = status(&conn, &store, &dir).unwrap();
        assert!(!s.has_password && !s.ready, "no password, not ready");

        save(&conn, &store, &cfg(), Some(PASSWORD)).unwrap();
        crate::services::settings_service::enable_sync(&conn).unwrap();
        assert!(status(&conn, &store, &dir).unwrap().sync_enabled);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_broken_credential_store_is_reported_not_raised() {
        let conn = db();
        let store = MemoryPasswordStore::default();
        save(&conn, &store, &cfg(), Some(PASSWORD)).unwrap();
        store.broken.store(true, Ordering::SeqCst);
        let dir = temp_dir();
        let s = status(&conn, &store, &dir).unwrap();
        assert!(!s.has_password && !s.ready);
        assert!(s.credential_store_error.unwrap().contains("credential store"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_status_json_never_contains_the_password() {
        let conn = db();
        let store = MemoryPasswordStore::default();
        let dir = temp_dir();
        std::fs::write(dir.join(CA_FILE_NAME), TEST_CA_PEM).unwrap();
        save(&conn, &store, &cfg(), Some(PASSWORD)).unwrap();
        let json = serde_json::to_value(status(&conn, &store, &dir).unwrap()).unwrap();
        let text = json.to_string();
        assert!(!text.contains(PASSWORD), "{text}");
        assert!(!text.contains("BEGIN CERTIFICATE"), "the certificate text is not sent either");
        let obj = json.as_object().unwrap();
        for key in obj.keys().chain(json["config"].as_object().unwrap().keys()) {
            assert!(!key.contains("secret") && !key.contains("token") && key != "password", "{key}");
        }
        assert_eq!(json["has_password"], true);
        assert_eq!(json["ca"], "ready");
        assert_eq!(json["ready"], true);
        assert_eq!(json["config"]["host"], "db.example.com");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_half_saved_row_is_reported_not_guessed() {
        let conn = db();
        conn.execute("UPDATE settings SET sync_host = 'x' WHERE id = 1", []).unwrap();
        assert!(matches!(load(&conn), Err(AppError::Internal(_))));
    }

    #[test]
    fn sync_config_json_has_no_secret_field() {
        let json = serde_json::to_value(cfg()).unwrap();
        let keys: Vec<&String> = json.as_object().unwrap().keys().collect();
        assert_eq!(keys.len(), 4);
        assert!(keys.iter().all(|k| !k.contains("pass") && !k.contains("secret") && !k.contains("token")));
    }

    #[test]
    fn import_stores_a_pem_that_load_ca_and_the_tls_setup_accept() {
        let dir = temp_dir();
        let r = import_ca(&dir, TEST_CA_PEM.as_bytes()).unwrap();
        assert_eq!(r.certificates, 1);
        let stored = load_ca(&dir).unwrap();
        assert_eq!(r.stored_bytes, stored.len());
        // the same bytes the connection code reads build a verifying TLS config
        assert!(crate::sync::postgres::build_tls_config(&stored).is_ok());
        assert_eq!(status(&db(), &MemoryPasswordStore::default(), &dir).unwrap().ca, CaState::Ready);
    }

    #[test]
    fn import_accepts_a_der_file_and_stores_it_as_pem() {
        use base64::engine::general_purpose::STANDARD;
        use base64::Engine;
        let dir = temp_dir();
        let b64: String = TEST_CA_PEM.lines().filter(|l| !l.starts_with("-----")).collect();
        let der = STANDARD.decode(b64).unwrap();
        assert_eq!(der[0], 0x30);
        let r = import_ca(&dir, &der).unwrap();
        assert_eq!(r.certificates, 1);
        let text = String::from_utf8(std::fs::read(dir.join(CA_FILE_NAME)).unwrap()).unwrap();
        assert!(text.starts_with("-----BEGIN CERTIFICATE-----\n") && text.ends_with("-----END CERTIFICATE-----\n"));
        assert!(text.lines().all(|l| l.len() <= 64 || l.starts_with("-----")));
        // same certificate as the PEM import
        let dir2 = temp_dir();
        import_ca(&dir2, TEST_CA_PEM.as_bytes()).unwrap();
        assert_eq!(std::fs::read(dir.join(CA_FILE_NAME)).unwrap(), std::fs::read(dir2.join(CA_FILE_NAME)).unwrap());
    }

    #[test]
    fn import_keeps_only_the_certificates_of_a_chain() {
        let dir = temp_dir();
        let chain = format!("some notes\n{TEST_CA_PEM}\nmore notes\n{TEST_CA_PEM}");
        let r = import_ca(&dir, chain.as_bytes()).unwrap();
        assert_eq!(r.certificates, 2);
        let text = std::fs::read_to_string(dir.join(CA_FILE_NAME)).unwrap();
        assert_eq!(text.matches("-----BEGIN CERTIFICATE-----").count(), 2);
        assert!(!text.contains("notes"));
    }

    #[test]
    fn import_refuses_bad_files_and_keeps_the_existing_ca() {
        let dir = temp_dir();
        import_ca(&dir, TEST_CA_PEM.as_bytes()).unwrap();
        let before = std::fs::read(dir.join(CA_FILE_NAME)).unwrap();

        let with_key = format!("{TEST_CA_PEM}-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----\n");
        let too_big = vec![b'a'; MAX_CA_FILE_BYTES + 1];
        let bad: Vec<(&str, Vec<u8>)> = vec![
            ("empty", Vec::new()),
            ("blanks", b"  \n ".to_vec()),
            ("garbage", b"hello".to_vec()),
            ("private key", with_key.into_bytes()),
            ("bad base64", b"-----BEGIN CERTIFICATE-----\n!!!!\n-----END CERTIFICATE-----\n".to_vec()),
            ("too big", too_big),
        ];
        for (name, bytes) in bad {
            assert!(matches!(import_ca(&dir, &bytes), Err(AppError::Validation(_))), "{name}");
            assert_eq!(std::fs::read(dir.join(CA_FILE_NAME)).unwrap(), before, "{name}");
        }
        // no temp file is left behind
        assert!(!dir.join(format!("{CA_FILE_NAME}.tmp")).exists());
    }

    #[test]
    fn import_replaces_an_older_ca_and_creates_a_missing_folder() {
        let dir = temp_dir();
        std::fs::write(dir.join(CA_FILE_NAME), b"old damaged file").unwrap();
        assert_eq!(status(&db(), &MemoryPasswordStore::default(), &dir).unwrap().ca, CaState::Invalid);
        import_ca(&dir, TEST_CA_PEM.as_bytes()).unwrap();
        assert!(load_ca(&dir).is_ok());

        let nested = temp_dir().join("not").join("yet");
        import_ca(&nested, TEST_CA_PEM.as_bytes()).unwrap();
        assert!(load_ca(&nested).is_ok());
    }

    #[test]
    fn import_result_has_no_certificate_text() {
        let dir = temp_dir();
        let json = serde_json::to_value(import_ca(&dir, TEST_CA_PEM.as_bytes()).unwrap()).unwrap();
        assert_eq!(json["certificates"], 1);
        let text = json.to_string();
        assert!(!text.contains("BEGIN") && !text.contains("MIIB"));
    }
}
