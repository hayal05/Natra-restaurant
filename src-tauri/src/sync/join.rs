//! Joining an existing restaurant from a new device (P3-28).
//!
//! The second computer of a restaurant never creates an account. It is given the sync connection
//! and the restaurant's id, downloads everything the restaurant has in the cloud (including the
//! shared account row), and then shows the normal login screen: the same username and password
//! work offline against the synced hash (docs/OFFLINE_SYNC_PLAN.md, "Accounts").
//!
//! STEPS (`run`)
//! 1. `prepare` (local, before any network): the device must be fresh (`ensure_fresh`: no
//!    administrator, no users, nothing queued); the restaurant id must be a UUID; the CA
//!    certificate is imported (or the one already imported is used); the connection and password
//!    are saved; `begin_join` replaces this device's own random restaurant id with the shared one,
//!    stamps the local settings row as OLD (1970) so the restaurant's settings row (name,
//!    currency, "is initialized") wins when it arrives, and resets the pull cursor to 0.
//! 2. connect, refuse an outdated database (`cycle::check_schema`), read EVERY change from the
//!    start (`pull::fetch_since`, own changes included) and apply them with the cursor in one
//!    transaction (`commit::apply_and_advance`, P3-21). Nothing is queued for pushing back.
//! 3. `finish` checks the result: the restaurant's settings arrived and at least one user exists.
//!    If not, the restaurant has no account in the cloud yet (the first computer has not synced
//!    its setup); the person is told so and may try again, because the device is still fresh.
//!    Only then is sync switched on.
//!
//! RETRY. Until step 3 succeeds the device stays "fresh", so a wrong id, a wrong password or a
//! network failure can simply be tried again. After success a second join is refused (the device
//! belongs to a restaurant now); `initialize_admin` is refused too (P3-29,
//! `auth_service::ensure_first_admin_allowed`): the pulled settings row says the restaurant is
//! initialized, any user row blocks it, and so do sync switched on, a pulled cursor and a saved
//! cloud connection, which also covers a join that stopped half way.

use std::path::Path;

use rusqlite::Connection;
use serde::Serialize;

use crate::database::Db;
use crate::errors::{AppError, AppResult};
use crate::services::settings_service;

use super::bound::BoundTransport;
use super::config::{self, SyncConfig};
use super::credentials::PasswordStore;
use super::postgres::{ConnectParams, PostgresTransport};
use super::transport::SyncTransport;
use super::{commit, cursor, cycle, pull};

/// What the join screen sends.
// No `Debug`: it holds the database password.
#[derive(Clone)]
pub struct JoinInput {
    pub host: String,
    pub port: u16,
    pub dbname: String,
    pub user: String,
    pub password: String,
    /// The restaurant's id (a UUID), from the first computer / the setup code.
    pub restaurant_id: String,
    /// The CA certificate file's bytes; `None` = use the one imported earlier.
    pub ca_bytes: Option<Vec<u8>>,
}

/// What a successful join tells the screen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct JoinReport {
    pub restaurant_id: String,
    /// Changes downloaded.
    pub pulled: usize,
    /// Accounts that can now log in on this device.
    pub users: i64,
}

/// Everything `run` needs after the local preparation.
pub struct Prepared {
    pub params: ConnectParams,
    pub ca: Vec<u8>,
    pub restaurant_id: String,
    pub device_id: String,
}

/// A device may join only while it is fresh: no administrator, no users, nothing waiting to be
/// pushed. Anything else means it already holds data of its own (or already joined), which a
/// join would mix with another restaurant's.
pub fn ensure_fresh(conn: &Connection) -> AppResult<()> {
    let initialized: bool = conn.query_row("SELECT is_initialized FROM settings WHERE id = 1", [], |r| r.get(0))?;
    let users: i64 = conn.query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0))?;
    let queued: i64 = conn.query_row("SELECT COUNT(*) FROM sync_queue", [], |r| r.get(0))?;
    if initialized || users > 0 || queued > 0 {
        return Err(AppError::Validation(
            "this computer is already set up; joining a restaurant only works on a new installation".into(),
        ));
    }
    Ok(())
}

/// Replace this device's own restaurant id by the shared one and make the restaurant's settings
/// row win when it arrives. Only on a fresh device (checked here again). Nothing is queued.
pub fn begin_join(conn: &Connection, restaurant_id: &str) -> AppResult<String> {
    ensure_fresh(conn)?;
    let parsed = uuid::Uuid::parse_str(restaurant_id.trim())
        .map_err(|_| AppError::Validation("the restaurant id must be a valid UUID".into()))?;
    let wanted = parsed.hyphenated().to_string();
    // An explicit, different `updated_at` is kept by the updated_at trigger (it only stamps
    // "now" when the value did not change).
    conn.execute(
        "UPDATE settings SET restaurant_id = ?1, updated_at = '1970-01-01 00:00:00' WHERE id = 1",
        [&wanted],
    )?;
    cursor::reset(conn)?;
    Ok(wanted)
}

/// Local part, before the network. See the module notes.
pub fn prepare(
    conn: &Connection,
    store: &dyn PasswordStore,
    app_data_dir: &Path,
    input: &JoinInput,
) -> AppResult<Prepared> {
    ensure_fresh(conn)?;
    uuid::Uuid::parse_str(input.restaurant_id.trim())
        .map_err(|_| AppError::Validation("the restaurant id must be a valid UUID".into()))?;

    let ca = match &input.ca_bytes {
        Some(bytes) => {
            config::import_ca(app_data_dir, bytes)?;
            config::load_ca(app_data_dir)?
        }
        None => config::load_ca(app_data_dir)?,
    };
    let cfg = SyncConfig {
        host: input.host.clone(),
        port: input.port,
        dbname: input.dbname.clone(),
        user: input.user.clone(),
    };
    config::save(conn, store, &cfg, Some(&input.password))?;
    let params = config::connect_params(conn, store)?
        .ok_or_else(|| AppError::Internal("the connection was saved but could not be read back".into()))?;

    let restaurant_id = begin_join(conn, &input.restaurant_id)?;
    let device_id = settings_service::ensure_device_id(conn)?;
    Ok(Prepared { params, ca, restaurant_id, device_id })
}

/// Download everything and apply it with the cursor, in one local transaction. Returns how many
/// changes arrived. The database lock is not held across a network call.
pub async fn pull_everything<T: SyncTransport>(db: &Db, transport: &T) -> AppResult<usize> {
    cycle::check_schema(transport).await?;
    let fetched = pull::fetch_since(transport, 0, pull::DEFAULT_PAGE_SIZE, true).await?;
    {
        let mut conn = db.lock();
        commit::apply_and_advance(&mut conn, &fetched)?;
    }
    Ok(fetched.changes.len())
}

/// Check what arrived and switch sync on. See the module notes (step 3).
pub fn finish(conn: &Connection, pulled: usize) -> AppResult<JoinReport> {
    let initialized: bool = conn.query_row("SELECT is_initialized FROM settings WHERE id = 1", [], |r| r.get(0))?;
    let users: i64 = conn.query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0))?;
    if !initialized || users == 0 {
        return Err(AppError::Sync(
            "the restaurant has no account in the cloud yet. Finish the setup on the first computer, \
             let it sync, then try again (also check the restaurant id)."
                .into(),
        ));
    }
    let restaurant_id: String =
        conn.query_row("SELECT restaurant_id FROM settings WHERE id = 1", [], |r| r.get(0))?;
    settings_service::enable_sync(conn)?;
    Ok(JoinReport { restaurant_id, pulled, users })
}

/// The whole join. `Err` = nothing was switched on; the device is still fresh (unless the very
/// last step already succeeded), so the person can correct the input and try again.
pub async fn run(db: &Db, store: &dyn PasswordStore, app_data_dir: &Path, input: &JoinInput) -> AppResult<JoinReport> {
    let ready = {
        let conn = db.lock();
        prepare(&conn, store, app_data_dir, input)?
    };
    let pg = PostgresTransport::connect(&ready.params, &ready.ca).await?;
    let transport = BoundTransport::new(pg, ready.restaurant_id, ready.device_id);
    let pulled = pull_everything(db, &transport).await?;
    let conn = db.lock();
    finish(&conn, pulled)
}

/// The join input held by a setup code (P3-31). Slow on purpose (the key derivation), so callers
/// on an async thread use `run_with_setup_code`. A wrong passphrase and a damaged code give the
/// same error (see `setup_code::decrypt`). Nothing is written.
pub fn input_from_setup_code(code: &str, passphrase: &str) -> AppResult<JoinInput> {
    let payload = super::setup_code::decrypt(code, passphrase)?;
    let ca_bytes = payload.ca_bytes()?;
    Ok(JoinInput {
        host: payload.host.clone(),
        port: payload.port,
        dbname: payload.dbname.clone(),
        user: payload.user.clone(),
        password: payload.password.clone(),
        restaurant_id: payload.restaurant_id.clone(),
        ca_bytes: Some(ca_bytes),
    })
}

/// Join with a setup code instead of typed fields: the same refusals and the same flow as `run`.
/// The device is checked FIRST (`ensure_fresh`, cheap) so a computer that is already set up never
/// even decrypts; then the code is opened on a blocking thread (the Argon2 work takes a moment)
/// without holding the database lock; then `run`. A wrong passphrase or damaged code leaves the
/// device exactly as it was (nothing saved, nothing stored, id untouched).
pub async fn run_with_setup_code(
    db: &Db,
    store: &dyn PasswordStore,
    app_data_dir: &Path,
    code: String,
    passphrase: String,
) -> AppResult<JoinReport> {
    {
        let conn = db.lock();
        ensure_fresh(&conn)?;
    }
    let input = tokio::task::spawn_blocking(move || input_from_setup_code(&code, &passphrase))
        .await
        .map_err(|e| AppError::Internal(format!("the setup code could not be opened: {e}")))??;
    run(db, store, app_data_dir, &input).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::migrations;
    use crate::services::auth_service;
    use crate::sync::credentials::MemoryPasswordStore;
    use crate::sync::queue;
    use crate::sync::transport::{PullChange, PullPage, PushBatch, PushResponse};
    use std::sync::Mutex;

    fn fresh_db() -> Db {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        migrations::run(&conn).unwrap();
        settings_service::ensure_device_id(&conn).unwrap();
        settings_service::backfill_restaurant_id(&conn).unwrap();
        settings_service::ensure_restaurant_id(&conn).unwrap();
        Db(Mutex::new(conn))
    }

    /// The first computer: sets up the restaurant and returns (its restaurant id, what it would push).
    fn first_computer() -> (String, Vec<PullChange>) {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        migrations::run(&conn).unwrap();
        settings_service::ensure_device_id(&conn).unwrap();
        auth_service::initialize_admin(&mut conn, "owner", "correct horse", "The Owner").unwrap();
        let restaurant_id = settings_service::get_settings(&conn).unwrap().restaurant_id.unwrap();
        let changes = queue::pending(&conn, 100)
            .unwrap()
            .into_iter()
            .enumerate()
            .map(|(i, e)| PullChange {
                seq: i as i64 + 1,
                table_name: e.table_name,
                record_id: e.record_id,
                op: e.operation.as_str().to_string(),
                payload: serde_json::from_str(e.payload.as_deref().unwrap()).unwrap(),
                device_id: Some("first-computer".into()),
                created_at: None,
            })
            .collect();
        (restaurant_id, changes)
    }

    struct Cloud {
        changes: Vec<PullChange>,
        version: i32,
    }

    impl SyncTransport for Cloud {
        async fn push(&self, _b: &PushBatch) -> AppResult<PushResponse> {
            panic!("joining never pushes");
        }
        async fn pull(&self, since: i64, _limit: u32, _own: bool) -> AppResult<PullPage> {
            let changes: Vec<PullChange> = self.changes.iter().filter(|c| c.seq > since).cloned().collect();
            let latest = self.changes.last().map_or(0, |c| c.seq);
            Ok(PullPage { next_cursor: latest.max(since), has_more: false, latest_seq: latest, count: changes.len() as i64, changes })
        }
        async fn schema_version(&self) -> AppResult<i32> {
            Ok(self.version)
        }
    }

    fn required() -> i32 {
        crate::sync::connection_test::REQUIRED_SCHEMA_VERSION
    }

    #[tokio::test]
    async fn the_second_computer_downloads_the_account_and_can_log_in_offline() {
        let (restaurant_id, changes) = first_computer();
        let db = fresh_db();
        let own_id = {
            let conn = db.lock();
            settings_service::get_settings(&conn).unwrap().restaurant_id.unwrap()
        };
        assert_ne!(own_id, restaurant_id, "a fresh device starts with its own random id");

        {
            let conn = db.lock();
            begin_join(&conn, &restaurant_id).unwrap();
        }
        let pulled = pull_everything(&db, &Cloud { changes: changes.clone(), version: required() }).await.unwrap();
        assert_eq!(pulled, changes.len());

        let conn = db.lock();
        let report = finish(&conn, pulled).unwrap();
        assert_eq!(report.restaurant_id, restaurant_id);
        assert_eq!(report.users, 1);
        let s = settings_service::get_settings(&conn).unwrap();
        assert!(s.is_initialized, "the restaurant's settings row won");
        assert!(s.sync_enabled);
        assert_eq!(s.restaurant_id.as_deref(), Some(restaurant_id.as_str()));
        assert_eq!(cursor::read(&conn).unwrap(), changes.last().unwrap().seq);

        // The shared account works here, and no second administrator was created.
        let user = auth_service::login(&conn, "owner", "correct horse").unwrap();
        assert_eq!(user.username, "owner");
        let users: i64 = conn.query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0)).unwrap();
        assert_eq!(users, 1);
        // Applying the download queued nothing for pushing back.
        assert_eq!(queue::pending(&conn, 100).unwrap().len(), 0);
    }

    #[tokio::test]
    async fn after_joining_no_second_administrator_can_be_created() {
        let (restaurant_id, changes) = first_computer();
        let db = fresh_db();
        {
            let conn = db.lock();
            begin_join(&conn, &restaurant_id).unwrap();
        }
        let pulled = pull_everything(&db, &Cloud { changes, version: required() }).await.unwrap();
        let mut conn = db.lock();
        finish(&conn, pulled).unwrap();

        let err = auth_service::initialize_admin(&mut conn, "intruder", "password123", "Second Admin").unwrap_err();
        assert!(matches!(err, AppError::AlreadyInitialized), "{err}");
        let users: i64 = conn.query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0)).unwrap();
        assert_eq!(users, 1, "still only the shared account");
        assert_eq!(queue::pending(&conn, 100).unwrap().len(), 0, "nothing queued by the refusal");
    }

    #[test]
    fn a_half_finished_join_cannot_be_turned_into_a_new_restaurant() {
        // `prepare` has saved the connection and adopted the shared id, but nothing was
        // downloaded yet (the network failed): "New restaurant" must still be refused.
        let db = fresh_db();
        let mut conn = db.lock();
        begin_join(&conn, &uuid::Uuid::new_v4().to_string()).unwrap();
        conn.execute("UPDATE settings SET sync_host = 'db.example.com' WHERE id = 1", []).unwrap();

        let err = auth_service::initialize_admin(&mut conn, "owner", "password123", "Owner").unwrap_err();
        assert!(matches!(err, AppError::Validation(_)), "{err}");
        assert!(err.to_string().contains("joining an existing restaurant"), "{err}");
        assert!(!settings_service::get_settings(&conn).unwrap().is_initialized);
        let users: i64 = conn.query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0)).unwrap();
        assert_eq!(users, 0);
        // The join itself can still be retried.
        ensure_fresh(&conn).unwrap();
    }

    #[tokio::test]
    async fn a_restaurant_without_an_account_yet_is_reported_and_can_be_retried() {
        let (restaurant_id, _) = first_computer();
        let db = fresh_db();
        {
            let conn = db.lock();
            begin_join(&conn, &restaurant_id).unwrap();
        }
        let pulled = pull_everything(&db, &Cloud { changes: vec![], version: required() }).await.unwrap();
        let conn = db.lock();
        let err = finish(&conn, pulled).unwrap_err();
        assert!(err.to_string().contains("no account in the cloud yet"), "{err}");
        assert!(!settings_service::get_settings(&conn).unwrap().sync_enabled, "sync stays off");
        ensure_fresh(&conn).expect("still fresh, so the person can try again");
    }

    #[tokio::test]
    async fn an_outdated_database_is_refused_before_anything_is_applied() {
        let (restaurant_id, changes) = first_computer();
        let db = fresh_db();
        {
            let conn = db.lock();
            begin_join(&conn, &restaurant_id).unwrap();
        }
        let err = pull_everything(&db, &Cloud { changes, version: required() - 1 }).await.unwrap_err();
        assert!(err.to_string().contains("needs version"), "{err}");
        let conn = db.lock();
        assert_eq!(cursor::read(&conn).unwrap(), 0);
        let users: i64 = conn.query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0)).unwrap();
        assert_eq!(users, 0);
    }

    #[test]
    fn a_device_that_is_already_set_up_cannot_join() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        migrations::run(&conn).unwrap();
        settings_service::ensure_device_id(&conn).unwrap();
        auth_service::initialize_admin(&mut conn, "own", "password123", "Own Admin").unwrap();
        let other = uuid::Uuid::new_v4().to_string();
        let err = begin_join(&conn, &other).unwrap_err();
        assert!(err.to_string().contains("already set up"), "{err}");
        // Its own restaurant id is untouched.
        assert_ne!(settings_service::get_settings(&conn).unwrap().restaurant_id.as_deref(), Some(other.as_str()));
    }

    #[test]
    fn a_device_with_waiting_changes_cannot_join_either() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        migrations::run(&conn).unwrap();
        queue::enqueue(&conn, "waiters", "w1", queue::Operation::Insert, Some(&serde_json::json!({ "id": "w1" }))).unwrap();
        assert!(ensure_fresh(&conn).is_err());
    }

    #[test]
    fn a_bad_restaurant_id_is_refused_before_anything_is_written() {
        let db = fresh_db();
        let conn = db.lock();
        let before = settings_service::get_settings(&conn).unwrap().restaurant_id;
        assert!(begin_join(&conn, "not-a-uuid").is_err());
        assert_eq!(settings_service::get_settings(&conn).unwrap().restaurant_id, before);
        let store = MemoryPasswordStore::default();
        let input = JoinInput {
            host: "db.example.com".into(),
            port: 5432,
            dbname: "natra".into(),
            user: "natra_app".into(),
            password: "secret".into(),
            restaurant_id: "nope".into(),
            ca_bytes: None,
        };
        assert!(prepare(&conn, &store, &std::env::temp_dir().join("natra-no-such-folder"), &input).is_err());
        assert_eq!(store.get().unwrap(), None, "no password was stored for a refused join");
    }

    #[test]
    fn begin_join_adopts_the_id_stamps_the_settings_old_and_resets_the_cursor() {
        let db = fresh_db();
        let conn = db.lock();
        cursor::advance(&conn, 9).unwrap();
        let id = uuid::Uuid::new_v4().to_string().to_uppercase();
        let adopted = begin_join(&conn, &format!("  {id}  ")).unwrap();
        assert_eq!(adopted, id.to_lowercase());
        let (rid, updated): (String, String) = conn
            .query_row("SELECT restaurant_id, updated_at FROM settings WHERE id = 1", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        assert_eq!(rid, adopted);
        assert_eq!(updated, "1970-01-01 00:00:00");
        assert_eq!(cursor::read(&conn).unwrap(), 0);
    }

    fn code_for(restaurant_id: &str, passphrase: &str) -> String {
        use crate::sync::setup_code::{encrypt_with, KdfCost, SetupPayload};
        let payload = SetupPayload {
            restaurant_id: restaurant_id.into(),
            host: "db.example.com".into(),
            port: 5432,
            dbname: "natra".into(),
            user: "natra_app".into(),
            password: "S3cret-Db-Password!".into(),
            ca: base64::Engine::encode(&base64::engine::general_purpose::STANDARD, b"CA FILE BYTES"),
        };
        encrypt_with(&payload, passphrase, KdfCost { m_kib: 8, t: 1, p: 1 }).unwrap()
    }

    #[test]
    fn a_setup_code_becomes_the_same_input_as_typing_it() {
        let id = uuid::Uuid::new_v4().to_string();
        let code = code_for(&id, "correct horse battery");
        let input = input_from_setup_code(&code, "correct horse battery").unwrap();
        assert_eq!(
            (input.host.as_str(), input.port, input.dbname.as_str(), input.user.as_str()),
            ("db.example.com", 5432, "natra", "natra_app")
        );
        assert_eq!(input.password, "S3cret-Db-Password!");
        assert_eq!(input.restaurant_id, id);
        assert_eq!(input.ca_bytes.as_deref(), Some(&b"CA FILE BYTES"[..]));
    }

    #[test]
    fn a_wrong_passphrase_gives_no_input() {
        let code = code_for(&uuid::Uuid::new_v4().to_string(), "correct horse battery");
        let err = input_from_setup_code(&code, "not the passphrase").err().unwrap();
        assert!(err.to_string().contains("wrong passphrase"), "{err}");
    }

    #[tokio::test]
    async fn a_wrong_passphrase_leaves_the_new_device_exactly_as_it_was() {
        let db = fresh_db();
        let before = {
            let conn = db.lock();
            settings_service::get_settings(&conn).unwrap().restaurant_id
        };
        let store = MemoryPasswordStore::default();
        let code = code_for(&uuid::Uuid::new_v4().to_string(), "correct horse battery");
        let dir = std::env::temp_dir().join("natra-no-such-folder");

        let err = run_with_setup_code(&db, &store, &dir, code, "wrong passphrase".into()).await.unwrap_err();
        assert!(err.to_string().contains("wrong passphrase"), "{err}");

        let conn = db.lock();
        ensure_fresh(&conn).expect("still fresh, so the person can try again");
        assert_eq!(settings_service::get_settings(&conn).unwrap().restaurant_id, before, "id untouched");
        assert!(config::load(&conn).unwrap().is_none(), "no connection saved");
        assert_eq!(store.get().unwrap(), None, "no password stored");
        assert_eq!(cursor::read(&conn).unwrap(), 0);
    }

    #[tokio::test]
    async fn a_device_that_is_already_set_up_refuses_before_opening_the_code() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        migrations::run(&conn).unwrap();
        settings_service::ensure_device_id(&conn).unwrap();
        auth_service::initialize_admin(&mut conn, "own", "password123", "Own Admin").unwrap();
        let db = Db(Mutex::new(conn));
        let store = MemoryPasswordStore::default();

        // The code is garbage: the refusal must be the "already set up" one, not a code error.
        let err = run_with_setup_code(&db, &store, &std::env::temp_dir(), "garbage".into(), "whatever pass".into())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("already set up"), "{err}");
    }

    #[tokio::test]
    async fn something_that_is_not_a_setup_code_is_reported_plainly() {
        let db = fresh_db();
        let store = MemoryPasswordStore::default();
        let err = run_with_setup_code(&db, &store, &std::env::temp_dir(), "hello".into(), "whatever pass".into())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("not a NATRA setup code"), "{err}");
        let conn = db.lock();
        ensure_fresh(&conn).unwrap();
    }
}
