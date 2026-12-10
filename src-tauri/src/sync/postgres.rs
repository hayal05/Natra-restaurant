//! PostgreSQL connection of the sync client (P3-04).
//!
//! `PostgresTransport::connect` opens ONE TLS connection to the Raff database. TLS is
//! mandatory and always verified: `SslMode::Require` (no fallback to plain text), the server
//! certificate must chain to the CA certificate that was imported (P3-10) and must match the
//! host name. There is no setting that switches verification off (docs/OFFLINE_SYNC_PLAN.md,
//! rule 5). The CA is passed in as bytes (PEM, or one DER certificate), so this module does
//! no file access and tests need no files.
//!
//! The password is only a field of `ConnectParams` while connecting. It comes from the OS
//! credential store (P3-05), is never logged, and `ConnectParams`' `Debug` hides it.
//!
//! This step only connects. The `SyncTransport` methods (`schema_version`, `push`, `pull`)
//! are implemented on top of `client()` in P3-07, P3-12 and P3-17.

use std::error::Error as _;
use std::sync::Arc;
use std::time::Duration;

use base64::{engine::general_purpose::STANDARD, Engine as _};
use rustls::pki_types::CertificateDer;
use tokio::task::JoinHandle;
use tokio_postgres::config::SslMode;
use tokio_postgres_rustls::MakeRustlsConnect;

use crate::errors::{AppError, AppResult};

/// How long to wait for the TCP + TLS + login handshake.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Limit for the WHOLE connect (TCP + TLS + login). A little above `CONNECT_TIMEOUT`, which
/// covers the TCP part only.
const CONNECT_DEADLINE: Duration = Duration::from_secs(15);

/// Where and as whom to connect. Built from the saved settings plus the stored password.
#[derive(Clone)]
pub struct ConnectParams {
    pub host: String,
    pub port: u16,
    pub dbname: String,
    pub user: String,
    pub password: String,
}

impl std::fmt::Debug for ConnectParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConnectParams")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("dbname", &self.dbname)
            .field("user", &self.user)
            .field("password", &"<hidden>")
            .finish()
    }
}

/// An open, TLS-verified connection. The background task that drives the socket stops
/// when this value is dropped.
pub struct PostgresTransport {
    client: tokio_postgres::Client,
    task: JoinHandle<()>,
}

impl Drop for PostgresTransport {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl PostgresTransport {
    /// Connect with TLS, verifying the server against `ca` (PEM text or one DER certificate).
    /// Must run inside a Tokio runtime (Tauri's async runtime is one).
    pub async fn connect(params: &ConnectParams, ca: &[u8]) -> AppResult<PostgresTransport> {
        let config = build_pg_config(params)?;
        let tls = MakeRustlsConnect::new(build_tls_config(ca)?);

        // `Config::connect_timeout` only limits the TCP connect; the TLS handshake and the login
        // come after it, so the whole attempt gets an outer limit too (P3-24): an offline or
        // black-holed network is reported within seconds, not minutes.
        let attempt = tokio::time::timeout(CONNECT_DEADLINE, config.connect(tls));
        let (client, connection) = match attempt.await {
            Ok(Ok(pair)) => pair,
            Ok(Err(e)) => {
                return Err(AppError::Sync(format!(
                    "could not connect to {}:{}: {}",
                    params.host,
                    params.port,
                    explain_connect_error(&e)
                )))
            }
            Err(_) => {
                return Err(AppError::Sync(format!(
                    "could not connect to {}:{}: no answer within {} s (is the internet connection down?)",
                    params.host,
                    params.port,
                    CONNECT_DEADLINE.as_secs()
                )))
            }
        };

        // The connection object does the actual socket I/O; it must be polled for the client to work.
        let task = tokio::spawn(async move {
            if let Err(e) = connection.await {
                eprintln!("[sync] database connection closed: {}", describe_error(&e));
            }
        });
        Ok(PostgresTransport { client, task })
    }

    /// The underlying client, for the transport methods of P3-07, P3-12 and P3-17.
    #[allow(dead_code)]
    pub(crate) fn client(&self) -> &tokio_postgres::Client {
        &self.client
    }

    /// False once the server or the network dropped the connection.
    pub fn is_open(&self) -> bool {
        !self.client.is_closed()
    }

    /// `SELECT schema_version()`: the highest applied `postgres/NNN_*.sql` number (0 = none).
    /// The `SyncTransport::schema_version` method (P3-12/P3-17) delegates here.
    pub async fn fetch_schema_version(&self) -> AppResult<i32> {
        let row = self
            .client
            .query_one("SELECT schema_version()", &[])
            .await
            .map_err(|e| AppError::Sync(explain_query_error(&e)))?;
        Ok(row.get::<_, i32>(0))
    }

    /// Send ONE batch with ONE `push_changes` call (P3-12). `Err` = nothing usable came back:
    /// the batch is too big (checked here, before the network), the call failed, or the server
    /// refused the whole batch (`ok: false`, e.g. `device_belongs_to_other_restaurant`; read the
    /// code with `transport::refusal_code`). Per-entry rule errors are inside `Ok`; map the
    /// answer with `push::PushOutcome::from_response`. Does not touch the local outbox.
    pub async fn push(&self, batch: &super::transport::PushBatch) -> AppResult<super::transport::PushResponse> {
        let payload = batch.to_json()?;
        let row = self
            .client
            .query_one("SELECT push_changes($1::jsonb)", &[&payload])
            .await
            .map_err(|e| AppError::Sync(explain_query_error(&e)))?;
        let answer: serde_json::Value = row.get(0);
        super::transport::PushResponse::from_json(answer)
    }

    /// Fetch ONE page of the server's change log with ONE `pull_changes` call (P3-17): changes
    /// of `restaurant_id` after `since` (a server `seq`; 0 for a new device), at most `limit`
    /// scanned rows (1..=`MAX_PULL_LIMIT`, checked here before the network). `include_own`
    /// also returns this device's own changes (needed to receive the merged row of an entry it
    /// pushed). Calling it registers/refreshes this device on the server and records `since` as
    /// the highest cursor the device confirmed. Keep reading while `has_more` (use
    /// `pull::fetch_since`); `Err` = the call failed or the server refused it (`ok: false`).
    /// Does not touch the local database, so no cursor moves here (P3-21).
    pub async fn pull(
        &self,
        restaurant_id: &str,
        device_id: &str,
        since: i64,
        limit: u32,
        include_own: bool,
    ) -> AppResult<super::transport::PullPage> {
        super::pull::check_page_request(since, limit)?;
        let row = self
            .client
            .query_one(
                "SELECT pull_changes($1::text::uuid, $2::text::uuid, $3::bigint, $4::int, $5::boolean)",
                &[&restaurant_id, &device_id, &since, &(limit as i32), &include_own],
            )
            .await
            .map_err(|e| AppError::Sync(explain_query_error(&e)))?;
        let answer: serde_json::Value = row.get(0);
        super::transport::PullPage::from_json(answer)
    }

    /// ONE `compact_change_log` call (P5-10c): the server removes old change-log rows that a
    /// newer row has replaced and that every recently seen device has pulled. Housekeeping:
    /// it never touches the local database. `keep_days` 1..=3650, `max_rows` 1..=100000 (the
    /// server checks both). `Err` = the call failed or the server refused it.
    pub async fn compact_change_log(
        &self,
        restaurant_id: &str,
        device_id: &str,
        keep_days: i32,
        max_rows: i32,
    ) -> AppResult<super::transport::CompactResult> {
        let row = self
            .client
            .query_one(
                "SELECT compact_change_log($1::text::uuid, $2::text::uuid, $3::int, $4::int)",
                &[&restaurant_id, &device_id, &keep_days, &max_rows],
            )
            .await
            .map_err(|e| AppError::Sync(explain_query_error(&e)))?;
        let answer: serde_json::Value = row.get(0);
        super::transport::CompactResult::from_json(answer)
    }

    /// ONE `storage_usage()` call (P5-11): the size of the cloud database in bytes. Read only,
    /// no arguments (the numbers are for the whole database, `postgres/027`). `Err` = the call
    /// failed, or the database has no 027 yet.
    pub async fn storage_usage(&self) -> AppResult<super::transport::StorageUsage> {
        let row = self
            .client
            .query_one("SELECT storage_usage()", &[])
            .await
            .map_err(|e| AppError::Sync(explain_query_error(&e)))?;
        let answer: serde_json::Value = row.get(0);
        super::transport::StorageUsage::from_json(answer)
    }

    /// ONE `license_status(<id>)` call (P4-32; `postgres/025`): is this license id still good, according to the
    /// cloud. Read only; the id is sent as text and cast on the server, so a malformed id is an error, not a crash.
    pub async fn license_status(&self, license_id: &str) -> AppResult<super::transport::LicenseStanding> {
        let row = self
            .client
            .query_one("SELECT license_status($1::text::uuid)", &[&license_id])
            .await
            .map_err(|e| AppError::Sync(explain_query_error(&e)))?;
        let answer: serde_json::Value = row.get(0);
        super::transport::LicenseStanding::from_json(answer, license_id)
    }

    /// What the logged-in database account may do, read from the catalog. Works for the
    /// restricted `natra_app` role (catalog functions need no table rights). A function that
    /// does not exist (schema not installed) counts as "not allowed", not as an error.
    pub async fn fetch_privilege_facts(&self) -> AppResult<PrivilegeFacts> {
        let row = self
            .client
            .query_one(PRIVILEGE_SQL, &[])
            .await
            .map_err(|e| AppError::Sync(explain_query_error(&e)))?;
        Ok(PrivilegeFacts {
            can_push: row.get(0),
            can_pull: row.get(1),
            can_create_in_public: row.get(2),
            is_superuser: row.get(3),
            can_create_roles_or_databases: row.get(4),
            directly_accessible_tables: row.get(5),
        })
    }

    /// Cheapest possible round trip (`SELECT 1`): proves login and TLS work end to end.
    pub async fn ping(&self) -> AppResult<()> {
        self.client.simple_query("SELECT 1").await.map_err(|e| AppError::Sync(describe_error(&e)))?;
        Ok(())
    }
}

/// What the account may do, as read by `PostgresTransport::fetch_privilege_facts`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrivilegeFacts {
    /// May call `push_changes(jsonb)`.
    pub can_push: bool,
    /// May call `pull_changes(uuid, uuid, bigint, integer, boolean)`.
    pub can_pull: bool,
    /// May create objects in schema `public`.
    pub can_create_in_public: bool,
    pub is_superuser: bool,
    pub can_create_roles_or_databases: bool,
    /// Tables/views in `public` it can read or change directly (the app role has none).
    pub directly_accessible_tables: i64,
}

/// One round trip. `to_regprocedure` gives NULL for a missing function and
/// `has_function_privilege(NULL, ..)` is NULL, which COALESCE turns into false.
const PRIVILEGE_SQL: &str = "SELECT
    COALESCE(has_function_privilege(to_regprocedure('push_changes(jsonb)'), 'EXECUTE'), false),
    COALESCE(has_function_privilege(to_regprocedure('pull_changes(uuid,uuid,bigint,integer,boolean)'), 'EXECUTE'), false),
    has_schema_privilege('public', 'CREATE'),
    COALESCE((SELECT rolsuper FROM pg_roles WHERE rolname = current_user), false),
    COALESCE((SELECT rolcreatedb OR rolcreaterole FROM pg_roles WHERE rolname = current_user), false),
    (SELECT count(*) FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
      WHERE n.nspname = 'public' AND c.relkind IN ('r', 'p', 'v', 'm')
        AND (has_table_privilege(c.oid, 'SELECT') OR has_table_privilege(c.oid, 'INSERT')
          OR has_table_privilege(c.oid, 'UPDATE') OR has_table_privilege(c.oid, 'DELETE')
          OR has_table_privilege(c.oid, 'TRUNCATE')))::int8";

/// The error text plus its causes. `tokio_postgres::Error::to_string()` alone only says
/// "error performing TLS handshake" and hides WHY (unknown CA, wrong host name, expired
/// certificate), which is exactly what the person has to read. A server-side error keeps the
/// server's own message (wrong password, unknown database, ...).
pub(crate) fn describe_error(err: &tokio_postgres::Error) -> String {
    if let Some(db) = err.as_db_error() {
        return format!("server error: {}", db.message());
    }
    let mut text = err.to_string();
    let mut source = err.source();
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}

/// A sentence a restaurant owner can act on for the usual connection failures, followed by
/// the technical text (never the password). Login and catalog errors come from the server's
/// error code; network and TLS failures are recognised in the text (`hint_for`).
pub(crate) fn explain_connect_error(err: &tokio_postgres::Error) -> String {
    use tokio_postgres::error::SqlState;
    let technical = describe_error(err);
    let code = err.code();
    let hint = if code == Some(&SqlState::INVALID_PASSWORD)
        || code == Some(&SqlState::INVALID_AUTHORIZATION_SPECIFICATION)
    {
        Some("the user name or password was refused")
    } else if code == Some(&SqlState::INVALID_CATALOG_NAME) {
        Some("the database name does not exist on that server")
    } else {
        hint_for(&technical)
    };
    match hint {
        Some(h) => format!("{h} ({technical})"),
        None => technical,
    }
}

/// Server error while running a query after the connection worked.
pub(crate) fn explain_query_error(err: &tokio_postgres::Error) -> String {
    use tokio_postgres::error::SqlState;
    if err.code() == Some(&SqlState::UNDEFINED_FUNCTION) {
        return "the NATRA functions are missing or this account may not call them; the database \
                setup (postgres/*.sql) may not be applied"
            .to_string();
    }
    if err.code() == Some(&SqlState::INSUFFICIENT_PRIVILEGE) {
        return "this database account may not call the NATRA functions".to_string();
    }
    describe_error(err)
}

/// Plain-language reason for a network/TLS failure, recognised from the error text.
/// Order matters: a certificate problem also says "handshake".
pub(crate) fn hint_for(text: &str) -> Option<&'static str> {
    let t = text.to_lowercase();
    let has = |needles: &[&str]| needles.iter().any(|n| t.contains(n));
    if has(&["invalid peer certificate", "unknownissuer", "unknown issuer", "not valid for name", "notvalidforname", "certificate expired", "notvalidyet", "certificate not yet valid"]) {
        Some("the server certificate is not signed by the imported CA, does not match the host name, or is out of date")
    } else if has(&["failed to lookup address", "no such host", "name or service not known", "nodename nor servname", "temporary failure in name resolution", "no address associated"]) {
        Some("the host name could not be found; check the spelling and the internet connection")
    } else if has(&["connection refused", "actively refused", "os error 10061"]) {
        Some("nothing is accepting connections at that host and port")
    } else if has(&["timed out", "timeout", "os error 10060"]) {
        Some("the server did not answer in time; check the internet connection, the host and the port")
    } else if has(&["tls handshake", "handshake", "tls"]) {
        Some("the TLS handshake failed; the server may not offer TLS on this port")
    } else {
        None
    }
}

/// The `tokio_postgres` configuration. Pure (no network), so it is unit-tested.
pub(crate) fn build_pg_config(params: &ConnectParams) -> AppResult<tokio_postgres::Config> {
    super::config::validate_endpoint(&params.host, params.port, &params.dbname, &params.user)?;
    if params.password.is_empty() {
        return Err(AppError::Validation("the database password is required".into()));
    }
    let host = params.host.trim();

    let mut config = tokio_postgres::Config::new();
    config
        .host(host)
        .port(params.port)
        .dbname(params.dbname.trim())
        .user(params.user.trim())
        .password(params.password.as_bytes())
        .application_name("natra")
        .connect_timeout(CONNECT_TIMEOUT)
        // `Require` = TLS or fail. The default (`Prefer`) would silently fall back to plain text.
        .ssl_mode(SslMode::Require);
    Ok(config)
}

/// rustls client configuration that trusts ONLY the imported CA. Pure, unit-tested.
pub(crate) fn build_tls_config(ca: &[u8]) -> AppResult<rustls::ClientConfig> {
    let mut roots = rustls::RootCertStore::empty();
    for cert in parse_ca_certificates(ca)? {
        roots
            .add(cert)
            .map_err(|e| AppError::Validation(format!("the CA certificate is not usable: {e}")))?;
    }
    // rustls is built without a default crypto provider (the `ring` one is chosen explicitly in
    // Cargo.toml, `aws-lc-rs` would need cmake/NASM on Windows), so it is passed in here.
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| AppError::Internal(format!("TLS setup failed: {e}")))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(config)
}

/// Certificates of a CA file: one or more PEM `CERTIFICATE` blocks, or a single DER certificate.
/// A file that contains a private key is refused, so a wrong file can never be imported by
/// accident (and the key is never read into memory further).
pub(crate) fn parse_ca_certificates(bytes: &[u8]) -> AppResult<Vec<CertificateDer<'static>>> {
    if bytes.iter().all(|b| b.is_ascii_whitespace()) {
        return Err(AppError::Validation("the CA certificate file is empty".into()));
    }
    let not_a_cert = || AppError::Validation("the file is not a CA certificate (expected PEM or DER)".into());

    let text = match std::str::from_utf8(bytes) {
        Ok(t) if t.contains("-----BEGIN ") => t,
        // Not PEM: accept one DER certificate (an ASN.1 SEQUENCE starts with 0x30).
        _ if bytes[0] == 0x30 => return Ok(vec![CertificateDer::from(bytes.to_vec())]),
        _ => return Err(not_a_cert()),
    };

    let mut certs = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("-----BEGIN ") {
        let after = &rest[start + "-----BEGIN ".len()..];
        let label_end = after.find("-----").ok_or_else(not_a_cert)?;
        let label = &after[..label_end];
        let body_start = label_end + "-----".len();
        let end_marker = format!("-----END {label}-----");
        let body_len = after[body_start..].find(&end_marker).ok_or_else(not_a_cert)?;
        let body = &after[body_start..body_start + body_len];

        if label.contains("PRIVATE KEY") {
            return Err(AppError::Validation(
                "this file contains a private key; import only the CA certificate".into(),
            ));
        }
        if label == "CERTIFICATE" {
            let b64: String = body.chars().filter(|c| !c.is_whitespace()).collect();
            let der = STANDARD.decode(b64).map_err(|_| not_a_cert())?;
            certs.push(CertificateDer::from(der));
        }
        rest = &after[body_start + body_len + end_marker.len()..];
    }
    if certs.is_empty() {
        return Err(not_a_cert());
    }
    Ok(certs)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Throwaway self-signed CA made only for these tests (CN "Natra Test CA"); it protects nothing.
    const TEST_CA_PEM: &str = "-----BEGIN CERTIFICATE-----
MIIBmDCCAT2gAwIBAgIUdfnLyBcViU1UVEht6OPi8pZ8l8MwCgYIKoZIzj0EAwIw
GDEWMBQGA1UEAwwNTmF0cmEgVGVzdCBDQTAgFw0yNjEyMDkwNzEwMDdaGA8yMTI2
MTExNTA3MTAwN1owGDEWMBQGA1UEAwwNTmF0cmEgVGVzdCBDQTBZMBMGByqGSM49
AgEGCCqGSM49AwEHA0IABAmQYzYpDoYLR+19OxPl+tH8U8SQ7JGwI5cxmaSnKrFd
vn5nxG7mceAfda0Jh3sE/MNot+dah/JQmIWA/gf2KeWjYzBhMB0GA1UdDgQWBBQn
SXFc+a4DuFNyIl1UOOn9rpqElDAfBgNVHSMEGDAWgBQnSXFc+a4DuFNyIl1UOOn9
rpqElDAPBgNVHRMBAf8EBTADAQH/MA4GA1UdDwEB/wQEAwIBBjAKBggqhkjOPQQD
AgNJADBGAiEAxU6lFO0GqHxWmGV5O9nadmHYjwELrml3YShqXmyssykCIQCttb++
z9SN/gpdI+AUBmJa2jdH+WamBXP+oeqS9ZRemg==
-----END CERTIFICATE-----
";

    fn params() -> ConnectParams {
        ConnectParams {
            host: "db.example.com".into(),
            port: 5432,
            dbname: "natra".into(),
            user: "natra_app".into(),
            password: "s3cret-pass".into(),
        }
    }

    fn test_ca_der() -> Vec<u8> {
        let b64: String = TEST_CA_PEM.lines().filter(|l| !l.starts_with("-----")).collect();
        STANDARD.decode(b64).unwrap()
    }

    #[test]
    fn pem_with_one_certificate_is_parsed() {
        let certs = parse_ca_certificates(TEST_CA_PEM.as_bytes()).unwrap();
        assert_eq!(certs.len(), 1);
        assert_eq!(certs[0].as_ref(), test_ca_der().as_slice());
    }

    #[test]
    fn pem_with_a_chain_gives_every_certificate() {
        let two = format!("{TEST_CA_PEM}\n{TEST_CA_PEM}");
        assert_eq!(parse_ca_certificates(two.as_bytes()).unwrap().len(), 2);
    }

    #[test]
    fn a_single_der_certificate_is_accepted() {
        let der = test_ca_der();
        let certs = parse_ca_certificates(&der).unwrap();
        assert_eq!(certs.len(), 1);
        assert_eq!(certs[0].as_ref(), der.as_slice());
    }

    #[test]
    fn empty_garbage_and_truncated_files_are_refused() {
        for bad in [&b""[..], b"   \n", b"hello world", b"\x00\x01\x02", b"-----BEGIN CERTIFICATE-----\nAAAA\n"] {
            assert!(matches!(parse_ca_certificates(bad), Err(AppError::Validation(_))), "{bad:?}");
        }
    }

    #[test]
    fn a_file_with_a_private_key_is_refused_even_next_to_a_certificate() {
        let mixed = format!("{TEST_CA_PEM}\n-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----\n");
        match parse_ca_certificates(mixed.as_bytes()) {
            Err(AppError::Validation(m)) => assert!(m.contains("private key"), "{m}"),
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    #[test]
    fn non_certificate_blocks_are_skipped() {
        let with_other = format!("-----BEGIN X509 CRL-----\nAAAA\n-----END X509 CRL-----\n{TEST_CA_PEM}");
        assert_eq!(parse_ca_certificates(with_other.as_bytes()).unwrap().len(), 1);
    }

    #[test]
    fn tls_config_builds_from_a_real_certificate_and_refuses_a_bad_one() {
        assert!(build_tls_config(TEST_CA_PEM.as_bytes()).is_ok());
        // Valid base64 but not a certificate: rejected when it is added to the trust store.
        let junk = "-----BEGIN CERTIFICATE-----\nAAAAAAAAAAAA\n-----END CERTIFICATE-----\n";
        assert!(build_tls_config(junk.as_bytes()).is_err());
    }

    #[test]
    fn pg_config_requires_tls_and_carries_the_fields() {
        let config = build_pg_config(&params()).unwrap();
        assert_eq!(config.get_ssl_mode(), SslMode::Require);
        assert_eq!(config.get_ports(), &[5432]);
        assert_eq!(config.get_user(), Some("natra_app"));
        assert_eq!(config.get_dbname(), Some("natra"));
        assert_eq!(config.get_password(), Some(&b"s3cret-pass"[..]));
        assert_eq!(config.get_connect_timeout(), Some(&CONNECT_TIMEOUT));
    }

    #[test]
    fn pg_config_trims_names_and_rejects_bad_input() {
        let mut p = params();
        p.host = "  db.example.com ".into();
        p.user = " natra_app ".into();
        let config = build_pg_config(&p).unwrap();
        assert_eq!(config.get_user(), Some("natra_app"));
        assert!(matches!(&config.get_hosts()[0], tokio_postgres::config::Host::Tcp(h) if h == "db.example.com"));

        for mutate in [
            (|p: &mut ConnectParams| p.host = "".into()) as fn(&mut ConnectParams),
            |p| p.host = "/var/run/postgresql".into(),
            |p| p.host = "bad host".into(),
            |p| p.port = 0,
            |p| p.dbname = "  ".into(),
            |p| p.user = "".into(),
            |p| p.password = "".into(),
        ] {
            let mut p = params();
            mutate(&mut p);
            assert!(matches!(build_pg_config(&p), Err(AppError::Validation(_))), "{p:?}");
        }
    }

    #[test]
    fn network_and_tls_failures_get_a_plain_sentence() {
        let cases = [
            ("error performing TLS handshake: invalid peer certificate: UnknownIssuer", "not signed by the imported CA"),
            ("invalid peer certificate: NotValidForName", "does not match the host name"),
            ("error connecting to server: failed to lookup address information: Name or service not known", "host name could not be found"),
            ("No connection could be made because the target machine actively refused it. (os error 10061)", "accepting connections"),
            ("connection timed out", "did not answer in time"),
            ("error performing TLS handshake: unexpected eof", "may not offer TLS"),
        ];
        for (text, expect) in cases {
            let hint = hint_for(text).unwrap_or_else(|| panic!("no hint for {text}"));
            assert!(hint.contains(expect), "{text} -> {hint}");
        }
        assert_eq!(hint_for("something else entirely"), None);
    }

    #[test]
    fn privilege_query_is_one_statement_with_six_columns() {
        assert_eq!(PRIVILEGE_SQL.matches(';').count(), 0);
        assert!(PRIVILEGE_SQL.contains("push_changes(jsonb)"));
        assert!(PRIVILEGE_SQL.contains("pull_changes(uuid,uuid,bigint,integer,boolean)"));
    }

    #[test]
    fn debug_output_hides_the_password() {
        let text = format!("{:?}", params());
        assert!(!text.contains("s3cret-pass"), "{text}");
        assert!(text.contains("db.example.com") && text.contains("<hidden>"));
    }

    #[tokio::test]
    async fn connect_refuses_bad_input_before_touching_the_network() {
        let mut p = params();
        p.host = "".into();
        assert!(matches!(PostgresTransport::connect(&p, TEST_CA_PEM.as_bytes()).await, Err(AppError::Validation(_))));
        assert!(matches!(PostgresTransport::connect(&params(), b"nope").await, Err(AppError::Validation(_))));
    }

    #[tokio::test]
    async fn connecting_to_a_closed_port_gives_a_readable_error_without_the_password() {
        let mut p = params();
        p.host = "127.0.0.1".into();
        p.port = 1; // nothing listens here
        let err = match PostgresTransport::connect(&p, TEST_CA_PEM.as_bytes()).await {
            Err(e) => e.to_string(),
            Ok(_) => panic!("nothing listens on port 1"),
        };
        assert!(err.contains("127.0.0.1:1"), "{err}");
        assert!(!err.contains("s3cret-pass"), "{err}");
    }

    /// MANUAL check of P3-04 (needs a PostgreSQL that offers TLS; the Docker scratch DB of P0-12
    /// does not unless you enable `ssl=on` with a certificate signed by your own CA):
    ///   NATRA_TEST_PG_HOST=localhost NATRA_TEST_PG_PORT=5432 NATRA_TEST_PG_DB=natra_dev \
    ///   NATRA_TEST_PG_USER=natra_app_dev NATRA_TEST_PG_PASSWORD=... NATRA_TEST_PG_CA=path\to\ca.crt \
    ///   cargo test --lib sync::postgres -- --ignored --nocapture
    /// The host must be a name the server certificate was issued for.
    #[tokio::test]
    #[ignore = "needs a TLS PostgreSQL, see the doc comment"]
    async fn manual_connect_to_a_real_database() {
        let var = |k: &str| std::env::var(k).unwrap_or_else(|_| panic!("set {k}"));
        let p = ConnectParams {
            host: var("NATRA_TEST_PG_HOST"),
            port: var("NATRA_TEST_PG_PORT").parse().expect("port"),
            dbname: var("NATRA_TEST_PG_DB"),
            user: var("NATRA_TEST_PG_USER"),
            password: var("NATRA_TEST_PG_PASSWORD"),
        };
        let ca = std::fs::read(var("NATRA_TEST_PG_CA")).expect("read the CA file");
        let transport = PostgresTransport::connect(&p, &ca).await.expect("connect");
        assert!(transport.is_open());
        transport.ping().await.expect("ping");
    }
}
