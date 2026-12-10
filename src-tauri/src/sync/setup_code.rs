//! Setup code (P3-30): this device's sync connection as ONE piece of text that another computer
//! can import (P3-31) instead of typing host, port, database, user, password, restaurant id and
//! choosing the CA file again.
//!
//! SECURITY. The code carries the cloud database password, so it is NEVER plaintext:
//! - key = Argon2id(passphrase, random 16-byte salt); the cost settings travel in the code, so
//!   they can be raised later without breaking old codes (import accepts a bounded range);
//! - encryption = ChaCha20-Poly1305 with a random 12-byte nonce. The header (version, cost
//!   settings, salt) is authenticated too, so changing any part of the code makes it fail;
//! - a wrong passphrase and a damaged code give the SAME message (nothing to tell an attacker);
//! - the passphrase must have at least 8 characters; it is chosen by the person at export time,
//!   is not stored anywhere and has nothing to do with the account password.
//!
//! FORMAT. `NATRA-SETUP-1:` + base64url (no padding) of a JSON header
//! `{v, kdf, m, t, p, salt, nonce, ct}` (binary fields in standard base64). The plaintext inside
//! `ct` is the JSON of `SetupPayload`. The text has no spaces or line breaks, so it can be pasted;
//! import ignores surrounding whitespace.
//!
//! Rules: no `Debug` output ever shows the password (manual `Debug`); errors never contain the
//! password, the passphrase or any decrypted text; export reads only, writes nothing, queues
//! nothing. The commands that use this (admin only) are in `commands/settings.rs`.

use std::path::Path;

use argon2::{Algorithm, Argon2, Params, Version};
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine as _;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use zeroize::Zeroize;

use crate::errors::{AppError, AppResult};

use super::config;
use super::credentials::PasswordStore;

/// Start of every setup code (the number is the format version).
pub const PREFIX: &str = "NATRA-SETUP-1:";
/// Format version inside the header.
const VERSION: u32 = 1;
const KDF_NAME: &str = "argon2id";
/// Shortest accepted passphrase, in characters.
pub const MIN_PASSPHRASE_CHARS: usize = 8;
/// Longest code import will look at (a CA file is at most 64 KB, so real codes are far shorter).
pub const MAX_CODE_BYTES: usize = 512 * 1024;

const SALT_LEN: usize = 16;
const NONCE_LEN: usize = 12;
const KEY_LEN: usize = 32;

/// Argon2id cost settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KdfCost {
    /// Memory in KiB.
    pub m_kib: u32,
    pub t: u32,
    pub p: u32,
}

/// What a real export uses: 64 MiB, 3 passes, 1 lane (about a third of a second on a laptop).
pub const EXPORT_COST: KdfCost = KdfCost { m_kib: 64 * 1024, t: 3, p: 1 };
/// Upper limits import accepts, so a hostile code cannot make the app allocate gigabytes.
const MAX_M_KIB: u32 = 256 * 1024;
const MAX_T: u32 = 10;
const MAX_P: u32 = 8;

/// Everything a new device needs to join. The CA certificate travels as base64 of the file.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetupPayload {
    pub restaurant_id: String,
    pub host: String,
    pub port: u16,
    pub dbname: String,
    pub user: String,
    pub password: String,
    /// Base64 (standard) of the CA certificate file as stored on this device.
    pub ca: String,
}

impl SetupPayload {
    /// The CA certificate file bytes.
    pub fn ca_bytes(&self) -> AppResult<Vec<u8>> {
        STANDARD
            .decode(self.ca.trim())
            .map_err(|_| AppError::Validation("the setup code holds a damaged certificate".into()))
    }
}

/// Hides the password and the certificate.
impl std::fmt::Debug for SetupPayload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SetupPayload")
            .field("restaurant_id", &self.restaurant_id)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("dbname", &self.dbname)
            .field("user", &self.user)
            .field("password", &"<hidden>")
            .field("ca", &"<hidden>")
            .finish()
    }
}

#[derive(Serialize, Deserialize)]
struct Envelope {
    v: u32,
    kdf: String,
    m: u32,
    t: u32,
    p: u32,
    salt: String,
    nonce: String,
    ct: String,
}

/// The text that is authenticated together with the encrypted payload.
fn header_text(v: u32, kdf: &str, cost: KdfCost, salt_b64: &str) -> String {
    format!("natra-setup|{v}|{kdf}|{}|{}|{}|{salt_b64}", cost.m_kib, cost.t, cost.p)
}

fn derive_key(passphrase: &str, salt: &[u8], cost: KdfCost) -> AppResult<[u8; KEY_LEN]> {
    let params = Params::new(cost.m_kib, cost.t, cost.p, Some(KEY_LEN))
        .map_err(|e| AppError::Validation(format!("the setup code uses unusable key settings ({e})")))?;
    let mut key = [0u8; KEY_LEN];
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(passphrase.as_bytes(), salt, &mut key)
        .map_err(|e| AppError::Internal(format!("could not derive the key ({e})")))?;
    Ok(key)
}

fn random_bytes<const N: usize>() -> AppResult<[u8; N]> {
    let mut buf = [0u8; N];
    getrandom::getrandom(&mut buf)
        .map_err(|e| AppError::Internal(format!("the system has no random numbers ({e})")))?;
    Ok(buf)
}

/// The one message for a wrong passphrase AND a damaged or changed code.
fn wrong_or_damaged() -> AppError {
    AppError::Validation("wrong passphrase, or the setup code is damaged".into())
}

fn check_passphrase(passphrase: &str) -> AppResult<()> {
    if passphrase.chars().count() < MIN_PASSPHRASE_CHARS {
        return Err(AppError::Validation(format!(
            "the passphrase needs at least {MIN_PASSPHRASE_CHARS} characters"
        )));
    }
    Ok(())
}

/// Encrypt a payload into a setup code. `cost` is `EXPORT_COST` in the app; tests use a cheap one.
pub fn encrypt_with(payload: &SetupPayload, passphrase: &str, cost: KdfCost) -> AppResult<String> {
    check_passphrase(passphrase)?;
    let salt = random_bytes::<SALT_LEN>()?;
    let nonce = random_bytes::<NONCE_LEN>()?;
    let salt_b64 = STANDARD.encode(salt);

    let mut key = derive_key(passphrase, &salt, cost)?;
    let mut plain = serde_json::to_vec(payload).map_err(|e| AppError::Internal(e.to_string()))?;
    let aad = header_text(VERSION, KDF_NAME, cost, &salt_b64);
    let sealed = ChaCha20Poly1305::new(Key::from_slice(&key))
        .encrypt(Nonce::from_slice(&nonce), Payload { msg: &plain, aad: aad.as_bytes() });
    key.zeroize();
    plain.zeroize();
    let ct = sealed.map_err(|_| AppError::Internal("could not encrypt the setup code".into()))?;

    let envelope = Envelope {
        v: VERSION,
        kdf: KDF_NAME.into(),
        m: cost.m_kib,
        t: cost.t,
        p: cost.p,
        salt: salt_b64,
        nonce: STANDARD.encode(nonce),
        ct: STANDARD.encode(ct),
    };
    let json = serde_json::to_vec(&envelope).map_err(|e| AppError::Internal(e.to_string()))?;
    Ok(format!("{PREFIX}{}", URL_SAFE_NO_PAD.encode(json)))
}

/// Encrypt with the real cost.
pub fn encrypt(payload: &SetupPayload, passphrase: &str) -> AppResult<String> {
    encrypt_with(payload, passphrase, EXPORT_COST)
}

/// Decrypt a setup code (used by the import, P3-31). A wrong passphrase, a damaged code and a
/// changed code all give the same error. Cost settings outside the accepted range are refused
/// BEFORE any key is derived.
pub fn decrypt(code: &str, passphrase: &str) -> AppResult<SetupPayload> {
    let code = code.trim();
    if code.len() > MAX_CODE_BYTES {
        return Err(AppError::Validation("this is not a NATRA setup code (too long)".into()));
    }
    let body = code
        .strip_prefix(PREFIX)
        .ok_or_else(|| AppError::Validation("this is not a NATRA setup code".into()))?;
    let json = URL_SAFE_NO_PAD.decode(body.trim()).map_err(|_| wrong_or_damaged())?;
    let env: Envelope = serde_json::from_slice(&json).map_err(|_| wrong_or_damaged())?;

    if env.v != VERSION || env.kdf != KDF_NAME {
        return Err(AppError::Validation(
            "this setup code comes from a different version of NATRA; export a new one".into(),
        ));
    }
    let cost = KdfCost { m_kib: env.m, t: env.t, p: env.p };
    if cost.m_kib == 0 || cost.m_kib > MAX_M_KIB || cost.t == 0 || cost.t > MAX_T || cost.p == 0 || cost.p > MAX_P {
        return Err(wrong_or_damaged());
    }
    let salt = STANDARD.decode(&env.salt).map_err(|_| wrong_or_damaged())?;
    let nonce = STANDARD.decode(&env.nonce).map_err(|_| wrong_or_damaged())?;
    let ct = STANDARD.decode(&env.ct).map_err(|_| wrong_or_damaged())?;
    if salt.len() != SALT_LEN || nonce.len() != NONCE_LEN {
        return Err(wrong_or_damaged());
    }

    let mut key = derive_key(passphrase, &salt, cost).map_err(|_| wrong_or_damaged())?;
    let aad = header_text(env.v, &env.kdf, cost, &env.salt);
    let opened = ChaCha20Poly1305::new(Key::from_slice(&key))
        .decrypt(Nonce::from_slice(&nonce), Payload { msg: &ct, aad: aad.as_bytes() });
    key.zeroize();
    let mut plain = opened.map_err(|_| wrong_or_damaged())?;
    let payload = serde_json::from_slice::<SetupPayload>(&plain).map_err(|_| wrong_or_damaged());
    plain.zeroize();
    payload
}

/// Collect what this device would hand to another one: the saved connection, its password from
/// the credential store, the imported CA file and the restaurant id. Refuses (readable text)
/// when the restaurant is not set up yet or no connection / password / CA is saved. Read-only.
pub fn build_payload(conn: &Connection, store: &dyn PasswordStore, app_data_dir: &Path) -> AppResult<SetupPayload> {
    let (initialized, restaurant_id): (bool, Option<String>) = conn.query_row(
        "SELECT is_initialized, restaurant_id FROM settings WHERE id = 1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let restaurant_id = restaurant_id.filter(|id| !id.trim().is_empty());
    let restaurant_id = match (initialized, restaurant_id) {
        (true, Some(id)) => id,
        _ => {
            return Err(AppError::Validation(
                "there is no restaurant to share yet; finish the first-run setup first".into(),
            ))
        }
    };
    let cfg = config::load(conn)?.ok_or_else(|| {
        AppError::Validation("no cloud connection is saved yet; save it in Settings > Sync first".into())
    })?;
    let password = store
        .get()?
        .filter(|p| !p.is_empty())
        .ok_or_else(|| AppError::Validation("the database password is not saved on this computer".into()))?;
    let ca = config::load_ca(app_data_dir)?;
    Ok(SetupPayload {
        restaurant_id,
        host: cfg.host,
        port: cfg.port,
        dbname: cfg.dbname,
        user: cfg.user,
        password,
        ca: STANDARD.encode(ca),
    })
}

/// The whole export: payload + encryption. The passphrase is checked FIRST, before anything is
/// read. Returns the setup code. (The command calls `build_payload` under the database lock and
/// `encrypt` after releasing it, because the key derivation takes a moment.)
pub fn export(
    conn: &Connection,
    store: &dyn PasswordStore,
    app_data_dir: &Path,
    passphrase: &str,
) -> AppResult<String> {
    check_passphrase(passphrase)?;
    encrypt(&build_payload(conn, store, app_data_dir)?, passphrase)
}

/// Passphrase rule shared with the command (checked before the database is touched).
pub fn validate_passphrase(passphrase: &str) -> AppResult<()> {
    check_passphrase(passphrase)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::migrations;
    use crate::services::{auth_service, settings_service};
    use crate::sync::config::SyncConfig;
    use crate::sync::credentials::MemoryPasswordStore;

    /// Cheap Argon2 settings so the tests stay fast (the format is the same).
    const CHEAP: KdfCost = KdfCost { m_kib: 8, t: 1, p: 1 };

    fn payload() -> SetupPayload {
        SetupPayload {
            restaurant_id: "0190aaaa-bbbb-7ccc-8ddd-eeeeffff0000".into(),
            host: "db.example.com".into(),
            port: 5432,
            dbname: "natra".into(),
            user: "natra_app".into(),
            password: "S3cret-Db-Password!".into(),
            ca: STANDARD.encode(b"-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n"),
        }
    }

    const PASS: &str = "correct horse battery";

    #[test]
    fn encrypt_then_decrypt_returns_the_same_payload() {
        let code = encrypt_with(&payload(), PASS, CHEAP).unwrap();
        assert!(code.starts_with(PREFIX));
        assert_eq!(decrypt(&code, PASS).unwrap(), payload());
        // Surrounding whitespace from a paste is fine.
        assert_eq!(decrypt(&format!("  {code}\n"), PASS).unwrap(), payload());
    }

    #[test]
    fn the_code_never_contains_the_secrets_in_plain_form() {
        let code = encrypt_with(&payload(), PASS, CHEAP).unwrap();
        for secret in ["S3cret-Db-Password!", "db.example.com", "natra_app", "0190aaaa-bbbb", "BEGIN CERTIFICATE"] {
            assert!(!code.contains(secret), "{secret} visible in the code");
        }
        // Not even after undoing the outer base64: the header is readable, the content is not.
        let body = code.strip_prefix(PREFIX).unwrap();
        let header = String::from_utf8(URL_SAFE_NO_PAD.decode(body).unwrap()).unwrap();
        for secret in ["S3cret-Db-Password!", "db.example.com", "natra_app", "0190aaaa-bbbb"] {
            assert!(!header.contains(secret), "{secret} visible in the header");
        }
        assert!(!code.contains(PASS));
        assert!(!code.contains(' ') && !code.contains('\n'), "one pasteable line");
    }

    #[test]
    fn a_wrong_passphrase_fails_with_the_same_message_as_a_damaged_code() {
        let code = encrypt_with(&payload(), PASS, CHEAP).unwrap();
        let wrong = decrypt(&code, "another passphrase").unwrap_err().to_string();
        assert!(wrong.contains("wrong passphrase, or the setup code is damaged"), "{wrong}");

        // Change one character in the middle (inside the salt / nonce / ciphertext).
        let mid = PREFIX.len() + (code.len() - PREFIX.len()) / 2;
        let replacement = if &code[mid..mid + 1] == "A" { "B" } else { "A" };
        let broken = format!("{}{}{}", &code[..mid], replacement, &code[mid + 1..]);
        let damaged = decrypt(&broken, PASS).unwrap_err().to_string();
        assert_eq!(wrong, damaged);
        assert!(!wrong.contains("S3cret"));
    }

    #[test]
    fn changing_any_part_of_the_code_is_detected() {
        let code = encrypt_with(&payload(), PASS, CHEAP).unwrap();
        let body = code.strip_prefix(PREFIX).unwrap();
        let json = String::from_utf8(URL_SAFE_NO_PAD.decode(body).unwrap()).unwrap();
        let mut env: serde_json::Value = serde_json::from_str(&json).unwrap();
        let rebuild = |env: &serde_json::Value| {
            format!("{PREFIX}{}", URL_SAFE_NO_PAD.encode(serde_json::to_vec(env).unwrap()))
        };

        // Cost settings are part of the authenticated header.
        let mut changed = env.clone();
        changed["t"] = serde_json::json!(2);
        assert!(decrypt(&rebuild(&changed), PASS).is_err());
        // Salt.
        let mut changed = env.clone();
        changed["salt"] = serde_json::json!(STANDARD.encode([7u8; SALT_LEN]));
        assert!(decrypt(&rebuild(&changed), PASS).is_err());
        // Ciphertext: flip one byte.
        let mut ct = STANDARD.decode(env["ct"].as_str().unwrap()).unwrap();
        ct[0] ^= 1;
        env["ct"] = serde_json::json!(STANDARD.encode(ct));
        assert!(decrypt(&rebuild(&env), PASS).is_err());
    }

    #[test]
    fn two_codes_for_the_same_payload_differ_and_both_open() {
        let a = encrypt_with(&payload(), PASS, CHEAP).unwrap();
        let b = encrypt_with(&payload(), PASS, CHEAP).unwrap();
        assert_ne!(a, b, "fresh salt and nonce every time");
        assert_eq!(decrypt(&a, PASS).unwrap(), decrypt(&b, PASS).unwrap());
    }

    #[test]
    fn a_short_passphrase_is_refused_before_anything_is_done() {
        let err = encrypt_with(&payload(), "short", CHEAP).unwrap_err().to_string();
        assert!(err.contains("at least 8 characters"), "{err}");
        assert!(validate_passphrase("1234567").is_err());
        assert!(validate_passphrase("12345678").is_ok());
        // Characters, not bytes: 8 accented letters are enough.
        assert!(validate_passphrase("éééééééé").is_ok());
    }

    #[test]
    fn things_that_are_not_setup_codes_are_refused() {
        assert!(decrypt("", PASS).unwrap_err().to_string().contains("not a NATRA setup code"));
        assert!(decrypt("hello world", PASS).unwrap_err().to_string().contains("not a NATRA setup code"));
        assert!(decrypt(&format!("{PREFIX}!!!not-base64!!!"), PASS).is_err());
        assert!(decrypt(&format!("{PREFIX}{}", URL_SAFE_NO_PAD.encode(b"{}")), PASS).is_err());
        let huge = format!("{PREFIX}{}", "A".repeat(MAX_CODE_BYTES + 1));
        assert!(decrypt(&huge, PASS).unwrap_err().to_string().contains("too long"));
    }

    #[test]
    fn a_hostile_cost_setting_is_refused_before_any_key_is_derived() {
        let code = encrypt_with(&payload(), PASS, CHEAP).unwrap();
        let body = code.strip_prefix(PREFIX).unwrap();
        let mut env: serde_json::Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(body).unwrap()).unwrap();
        env["m"] = serde_json::json!(4_000_000u32); // ~4 GB
        let hostile = format!("{PREFIX}{}", URL_SAFE_NO_PAD.encode(serde_json::to_vec(&env).unwrap()));
        let started = std::time::Instant::now();
        assert!(decrypt(&hostile, PASS).is_err());
        assert!(started.elapsed().as_secs() < 2, "refused without doing the work");
    }

    #[test]
    fn another_format_version_gets_a_clear_message() {
        let code = encrypt_with(&payload(), PASS, CHEAP).unwrap();
        let body = code.strip_prefix(PREFIX).unwrap();
        let mut env: serde_json::Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(body).unwrap()).unwrap();
        env["v"] = serde_json::json!(2);
        let other = format!("{PREFIX}{}", URL_SAFE_NO_PAD.encode(serde_json::to_vec(&env).unwrap()));
        assert!(decrypt(&other, PASS).unwrap_err().to_string().contains("different version"));
    }

    #[test]
    fn debug_output_hides_the_password_and_the_certificate() {
        let shown = format!("{:?}", payload());
        assert!(!shown.contains("S3cret-Db-Password!"));
        assert!(!shown.contains("BEGIN") && !shown.contains(&payload().ca));
        assert!(shown.contains("db.example.com"));
    }

    #[test]
    fn the_certificate_bytes_come_back_exactly() {
        let ca = b"-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n".to_vec();
        let code = encrypt_with(&payload(), PASS, CHEAP).unwrap();
        assert_eq!(decrypt(&code, PASS).unwrap().ca_bytes().unwrap(), ca);
    }

    // ── Collecting the payload from a real device state ──

    const TEST_CA_PEM: &str = "-----BEGIN CERTIFICATE-----\nMIIBmDCCAT2gAwIBAgIUdfnLyBcViU1UVEht6OPi8pZ8l8MwCgYIKoZIzj0EAwIw\nGDEWMBQGA1UEAwwNTmF0cmEgVGVzdCBDQTAgFw0yNjEyMDkwNzEwMDdaGA8yMTI2\nMTExNTA3MTAwN1owGDEWMBQGA1UEAwwNTmF0cmEgVGVzdCBDQTBZMBMGByqGSM49\nAgEGCCqGSM49AwEHA0IABAmQYzYpDoYLR+19OxPl+tH8U8SQ7JGwI5cxmaSnKrFd\nvn5nxG7mceAfda0Jh3sE/MNot+dah/JQmIWA/gf2KeWjYzBhMB0GA1UdDgQWBBQn\nSXFc+a4DuFNyIl1UOOn9rpqElDAfBgNVHSMEGDAWgBQnSXFc+a4DuFNyIl1UOOn9\nrpqElDAPBgNVHRMBAf8EBTADAQH/MA4GA1UdDwEB/wQEAwIBBjAKBggqhkjOPQQD\nAgNJADBGAiEAxU6lFO0GqHxWmGV5O9nadmHYjwELrml3YShqXmyssykCIQCttb++\nz9SN/gpdI+AUBmJa2jdH+WamBXP+oeqS9ZRemg==\n-----END CERTIFICATE-----\n";

    fn sample_ca() -> Vec<u8> {
        TEST_CA_PEM.as_bytes().to_vec()
    }

    fn set_up_device() -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        migrations::run(&conn).unwrap();
        settings_service::ensure_device_id(&conn).unwrap();
        auth_service::initialize_admin(&mut conn, "owner", "correct horse", "Owner").unwrap();
        conn
    }

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("natra-setup-code-{tag}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn export_needs_a_restaurant_a_connection_a_password_and_a_certificate() {
        let dir = temp_dir("missing");
        let store = MemoryPasswordStore::default();

        // Not set up at all.
        let fresh = Connection::open_in_memory().unwrap();
        migrations::run(&fresh).unwrap();
        let err = build_payload(&fresh, &store, &dir).unwrap_err().to_string();
        assert!(err.contains("no restaurant to share"), "{err}");

        // Set up, but no connection saved.
        let conn = set_up_device();
        let err = build_payload(&conn, &store, &dir).unwrap_err().to_string();
        assert!(err.contains("no cloud connection is saved"), "{err}");

        // Connection but no password.
        let cfg = SyncConfig { host: "db.example.com".into(), port: 5432, dbname: "natra".into(), user: "natra_app".into() };
        config::save(&conn, &store, &cfg, Some("pw")).unwrap();
        store.delete().unwrap();
        let err = build_payload(&conn, &store, &dir).unwrap_err().to_string();
        assert!(err.contains("password is not saved"), "{err}");

        // Password but no certificate.
        store.set("pw").unwrap();
        let err = build_payload(&conn, &store, &dir).unwrap_err().to_string();
        assert!(err.contains("No CA certificate"), "{err}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn export_of_a_real_device_round_trips_and_changes_nothing() {
        let ca = sample_ca();
        let dir = temp_dir("export");
        let conn = set_up_device();
        let store = MemoryPasswordStore::default();
        config::import_ca(&dir, &ca).unwrap();
        let cfg = SyncConfig { host: " db.example.com ".into(), port: 5432, dbname: "natra".into(), user: "natra_app".into() };
        config::save(&conn, &store, &cfg, Some("S3cret-Db-Password!")).unwrap();
        let queued_before = crate::sync::queue::pending(&conn, 100).unwrap().len();
        let id = settings_service::get_settings(&conn).unwrap().restaurant_id.unwrap();

        let built = build_payload(&conn, &store, &dir).unwrap();
        let code = encrypt_with(&built, PASS, CHEAP).unwrap();
        let opened = decrypt(&code, PASS).unwrap();
        assert_eq!(opened.restaurant_id, id);
        assert_eq!(opened.host, "db.example.com", "the saved, trimmed value");
        assert_eq!(opened.password, "S3cret-Db-Password!");
        assert_eq!(opened.ca_bytes().unwrap(), config::load_ca(&dir).unwrap());

        assert_eq!(crate::sync::queue::pending(&conn, 100).unwrap().len(), queued_before, "nothing queued");
        assert_eq!(store.get().unwrap().as_deref(), Some("S3cret-Db-Password!"), "password untouched");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_short_passphrase_stops_export_before_the_database_is_read() {
        // A connection that has no `settings` table at all: reading it would fail differently.
        let conn = Connection::open_in_memory().unwrap();
        let store = MemoryPasswordStore::default();
        let err = export(&conn, &store, &std::env::temp_dir(), "short").unwrap_err().to_string();
        assert!(err.contains("at least 8 characters"), "{err}");
    }
}
