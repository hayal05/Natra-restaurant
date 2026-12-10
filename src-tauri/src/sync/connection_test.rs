//! "Test connection" (P3-07): connect, read `schema_version()`, check what the account may do.
//!
//! Nothing is written to the database. The report is plain data for the Sync screen; the
//! password never appears in it. `build_report` is pure and unit-tested; `test_connection`
//! only adds the network calls.

use serde::Serialize;

use crate::errors::AppResult;

use super::postgres::{ConnectParams, PostgresTransport, PrivilegeFacts};

/// The `postgres/NNN_*.sql` number this app was built against (the last file, 027). A database
/// below it may miss rules the app relies on, so sync is refused until it is upgraded.
/// Raise it together with every new `postgres/NNN_*.sql`.
pub const REQUIRED_SCHEMA_VERSION: i32 = 27;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConnectionTestReport {
    /// Connection, login and TLS worked (a failure to connect is an `Err`, not a report).
    pub connected: bool,
    pub schema_version: i32,
    pub required_schema_version: i32,
    /// The database is at or above the version this app needs.
    pub schema_ok: bool,
    pub can_push: bool,
    pub can_pull: bool,
    /// Sync can work: schema ok and both functions callable.
    pub ok: bool,
    /// Reasons `ok` is false, as sentences for the person.
    pub problems: Vec<String>,
    /// The account can do more than sync needs (not a failure; the restricted `natra_app`
    /// account has none of these).
    pub excess_privileges: Vec<String>,
}

/// Why a database at `found` cannot be used by this app, as a sentence for the person; `None`
/// when it is fine (at or above `REQUIRED_SCHEMA_VERSION`). Shared by the connection test and by
/// every sync cycle (P3-25), so both say the same thing.
pub fn schema_problem(found: i32) -> Option<String> {
    let required = REQUIRED_SCHEMA_VERSION;
    if found <= 0 {
        Some("The NATRA database setup is not installed in this database.".to_string())
    } else if found < required {
        Some(format!(
            "The cloud database is at version {found} but this app needs version {required}. \
             Ask your administrator to apply the missing postgres/*.sql files."
        ))
    } else {
        None
    }
}

pub fn build_report(schema_version: i32, facts: &PrivilegeFacts) -> ConnectionTestReport {
    let required = REQUIRED_SCHEMA_VERSION;
    let schema_ok = schema_version >= required;

    let mut problems = Vec::new();
    problems.extend(schema_problem(schema_version));
    if !facts.can_push {
        problems.push("This account may not send changes (push_changes).".to_string());
    }
    if !facts.can_pull {
        problems.push("This account may not receive changes (pull_changes).".to_string());
    }

    let mut excess = Vec::new();
    if facts.is_superuser {
        excess.push("It is a superuser.".to_string());
    }
    if facts.can_create_roles_or_databases {
        excess.push("It can create databases or roles.".to_string());
    }
    if facts.can_create_in_public {
        excess.push("It can create objects in the database.".to_string());
    }
    if facts.directly_accessible_tables > 0 {
        excess.push(format!(
            "It can read or change {} table(s) directly. Use the restricted natra_app account.",
            facts.directly_accessible_tables
        ));
    }

    ConnectionTestReport {
        connected: true,
        schema_version,
        required_schema_version: required,
        schema_ok,
        can_push: facts.can_push,
        can_pull: facts.can_pull,
        ok: problems.is_empty(),
        problems,
        excess_privileges: excess,
    }
}

/// Connect, read the schema version and the privileges, and report. Errors (bad host, user,
/// password, TLS, missing CA) come back as `AppError::Sync` with a plain-language reason.
pub async fn test_connection(params: &ConnectParams, ca: &[u8]) -> AppResult<ConnectionTestReport> {
    let transport = PostgresTransport::connect(params, ca).await?;
    let version = transport.fetch_schema_version().await?;
    let facts = transport.fetch_privilege_facts().await?;
    Ok(build_report(version, &facts))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app_role() -> PrivilegeFacts {
        PrivilegeFacts {
            can_push: true,
            can_pull: true,
            can_create_in_public: false,
            is_superuser: false,
            can_create_roles_or_databases: false,
            directly_accessible_tables: 0,
        }
    }

    #[test]
    fn the_restricted_account_on_a_current_database_is_fully_ok() {
        let r = build_report(REQUIRED_SCHEMA_VERSION, &app_role());
        assert!(r.ok && r.schema_ok && r.can_push && r.can_pull && r.connected);
        assert!(r.problems.is_empty() && r.excess_privileges.is_empty());
    }

    #[test]
    fn a_newer_database_is_fine() {
        assert!(build_report(REQUIRED_SCHEMA_VERSION + 3, &app_role()).ok);
    }

    #[test]
    fn schema_problem_is_none_at_or_above_the_required_version() {
        assert_eq!(schema_problem(REQUIRED_SCHEMA_VERSION), None);
        assert_eq!(schema_problem(REQUIRED_SCHEMA_VERSION + 5), None);
        assert!(schema_problem(0).unwrap().contains("not installed"));
        assert!(schema_problem(REQUIRED_SCHEMA_VERSION - 1).unwrap().contains("needs version"));
    }

    #[test]
    fn an_old_database_is_refused_with_both_versions_in_the_message() {
        let r = build_report(REQUIRED_SCHEMA_VERSION - 1, &app_role());
        assert!(!r.ok && !r.schema_ok);
        assert_eq!(r.problems.len(), 1);
        assert!(r.problems[0].contains(&(REQUIRED_SCHEMA_VERSION - 1).to_string()));
        assert!(r.problems[0].contains(&REQUIRED_SCHEMA_VERSION.to_string()));
    }

    #[test]
    fn version_zero_means_not_installed() {
        let r = build_report(0, &app_role());
        assert!(!r.ok);
        assert!(r.problems[0].contains("not installed"));
    }

    #[test]
    fn missing_function_rights_are_problems_one_by_one() {
        let r = build_report(REQUIRED_SCHEMA_VERSION, &PrivilegeFacts { can_push: false, ..app_role() });
        assert!(!r.ok && !r.can_push && r.can_pull);
        assert_eq!(r.problems.len(), 1);
        assert!(r.problems[0].contains("push_changes"));
        let r = build_report(REQUIRED_SCHEMA_VERSION, &PrivilegeFacts { can_pull: false, can_push: false, ..app_role() });
        assert_eq!(r.problems.len(), 2);
    }

    #[test]
    fn a_powerful_account_works_but_is_flagged() {
        let admin = PrivilegeFacts {
            is_superuser: true,
            can_create_roles_or_databases: true,
            can_create_in_public: true,
            directly_accessible_tables: 14,
            ..app_role()
        };
        let r = build_report(REQUIRED_SCHEMA_VERSION, &admin);
        assert!(r.ok, "excess rights are a warning, not a failure");
        assert_eq!(r.excess_privileges.len(), 4);
        assert!(r.excess_privileges.iter().any(|m| m.contains("14 table(s)")));
    }

    #[test]
    fn the_report_serializes_without_any_secret() {
        let json = serde_json::to_value(build_report(REQUIRED_SCHEMA_VERSION, &app_role())).unwrap();
        let keys: Vec<&String> = json.as_object().unwrap().keys().collect();
        assert!(keys.iter().all(|k| !k.contains("pass") && !k.contains("secret") && !k.contains("token")));
        assert_eq!(json["ok"], true);
        assert_eq!(json["required_schema_version"], REQUIRED_SCHEMA_VERSION);
    }

    #[test]
    fn the_required_version_matches_the_last_postgres_file() {
        let newest = std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../postgres"))
            .unwrap()
            .filter_map(|e| e.ok())
            .filter_map(|e| e.file_name().to_str().and_then(|n| n.get(..3)).and_then(|n| n.parse::<i32>().ok()))
            .max()
            .unwrap();
        assert_eq!(REQUIRED_SCHEMA_VERSION, newest, "raise REQUIRED_SCHEMA_VERSION with the new postgres file");
    }
}
