pub mod auth;
pub mod backup;
pub mod dashboard;
pub mod expenses;
pub mod items;
pub mod license;
pub mod pos;
pub mod raw_materials;
pub mod month_closing;
pub mod reports;
pub mod settings;
pub mod waiters;

/// P1-87 audit. Tauri commands need a running app to call, so this test reads
/// the command sources instead: every `#[tauri::command]` must start with
/// `require_session(&session)?`, except the few that have to work while
/// logged out. A command added later without the check fails here, and so
/// does a new commands file that is not listed.
#[cfg(test)]
mod session_gate_audit {
    /// Work while logged out: first-run check, first-run setup, joining a restaurant (typed or with a setup code), login, logout.
    const OPEN_COMMANDS: &[&str] = &["is_initialized", "initialize_admin", "join_restaurant", "join_with_setup_code", "login", "logout"];

    const SOURCES: &[(&str, &str)] = &[
        ("auth.rs", include_str!("auth.rs")),
        ("backup.rs", include_str!("backup.rs")),
        ("dashboard.rs", include_str!("dashboard.rs")),
        ("expenses.rs", include_str!("expenses.rs")),
        ("items.rs", include_str!("items.rs")),
        ("license.rs", include_str!("license.rs")),
        ("month_closing.rs", include_str!("month_closing.rs")),
        ("pos.rs", include_str!("pos.rs")),
        ("raw_materials.rs", include_str!("raw_materials.rs")),
        ("reports.rs", include_str!("reports.rs")),
        ("settings.rs", include_str!("settings.rs")),
        ("waiters.rs", include_str!("waiters.rs")),
    ];

    /// P4-14: the only commands that work without a valid license, because they are how a license gets
    /// in (`commands/license.rs`, P4-15 and P4-22+). Every other command must start with the license gate.
    const LICENSE_OPEN_COMMANDS: &[&str] = &[
        "activation_status",
        "activate",
        "request_license",
        "check_license_request",
        "machine_code",
        "save_license_request",
        "link_license_request",
        "pending_license_request",
    ];

    /// (command name, body text up to the closing brace at column 0).
    fn commands_in(source: &str) -> Vec<(String, String)> {
        let mut found = Vec::new();
        for chunk in source.split("#[tauri::command]").skip(1) {
            let body = chunk.split("\n}\n").next().unwrap_or(chunk);
            let after_fn = body.split("fn ").nth(1).expect("a fn follows #[tauri::command]");
            let name = after_fn.split('(').next().unwrap().trim().to_string();
            found.push((name, body.to_string()));
        }
        found
    }

    #[test]
    fn every_command_requires_a_session_except_the_open_ones() {
        let mut checked = 0;
        for (file, source) in SOURCES {
            for (name, body) in commands_in(source) {
                if OPEN_COMMANDS.contains(&name.as_str()) || LICENSE_OPEN_COMMANDS.contains(&name.as_str()) {
                    continue;
                }
                assert!(
                    body.contains("require_session(&session)?"),
                    "{file}: command `{name}` does not call require_session"
                );
                checked += 1;
            }
        }
        assert!(checked >= 47, "expected to audit at least 47 commands, saw {checked}");
    }

    #[test]
    fn every_command_requires_a_license_except_the_activation_ones() {
        let mut checked = 0;
        for (file, source) in SOURCES {
            for (name, body) in commands_in(source) {
                if LICENSE_OPEN_COMMANDS.contains(&name.as_str()) {
                    continue;
                }
                // `login` and `checkout` re-verify from the files instead (P4-13): stronger than the cache.
                let gate = match name.as_str() {
                    "login" => "recheck_at_login(&license",
                    "checkout" => "recheck_at_checkout(&license",
                    _ => "require_license(&license)?",
                };
                let at = body.find(gate).unwrap_or_else(|| {
                    panic!("{file}: command `{name}` does not call the license gate `{gate}`")
                });
                // The license is checked before the session: a locked app must not even say \"not logged in\".
                if let Some(session_at) = body.find("require_session(&session)?") {
                    assert!(at < session_at, "{file}: `{name}` checks the session before the license");
                }
                checked += 1;
            }
        }
        assert!(checked >= 62, "expected to audit at least 62 commands, saw {checked}");
    }

    #[test]
    fn the_license_commands_are_open_and_live_only_in_license_rs() {
        // P4-15. They must NOT be gated (they are how a license gets in), and nothing else may hide in
        // license.rs without being on the open list.
        let license_rs = SOURCES.iter().find(|(f, _)| *f == "license.rs").expect("license.rs is audited").1;
        let in_file: Vec<(String, String)> = commands_in(license_rs);
        for must_exist in ["activation_status", "activate", "machine_code", "save_license_request", "request_license"] {
            assert!(in_file.iter().any(|(n, _)| n == must_exist), "{must_exist} missing from license.rs");
        }
        for (name, body) in &in_file {
            assert!(LICENSE_OPEN_COMMANDS.contains(&name.as_str()), "`{name}` in license.rs is not on the open list");
            assert!(!body.contains("require_license"), "`{name}` must not need a license");
            assert!(!body.contains("require_session"), "`{name}` must not need a login");
        }
        for (file, source) in SOURCES {
            if *file == "license.rs" {
                continue;
            }
            for (name, _) in commands_in(source) {
                assert!(
                    !LICENSE_OPEN_COMMANDS.contains(&name.as_str()),
                    "open license command `{name}` must live in license.rs, not {file}"
                );
            }
        }
    }

    #[test]
    fn the_open_commands_are_exactly_the_ones_in_auth_rs_and_nowhere_else() {
        let mut open_found: Vec<String> = Vec::new();
        for (file, source) in SOURCES {
            for (name, _) in commands_in(source) {
                if OPEN_COMMANDS.contains(&name.as_str()) {
                    assert_eq!(*file, "auth.rs", "open command `{name}` must live in auth.rs");
                    open_found.push(name);
                }
            }
        }
        open_found.sort();
        let mut expected: Vec<String> = OPEN_COMMANDS.iter().map(|s| s.to_string()).collect();
        expected.sort();
        assert_eq!(open_found, expected);
    }

    #[test]
    fn no_commands_file_is_missing_from_the_audit() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/src/commands");
        let mut on_disk: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".rs") && n != "mod.rs")
            .collect();
        on_disk.sort();
        let mut listed: Vec<String> = SOURCES.iter().map(|(f, _)| f.to_string()).collect();
        listed.sort();
        assert_eq!(on_disk, listed);
    }

    #[test]
    fn the_gated_login_commands_still_clear_or_set_the_session() {
        // Guards against someone "fixing" auth.rs by gating login itself.
        let auth = include_str!("auth.rs");
        assert!(!commands_in(auth)
            .iter()
            .any(|(n, b)| n == "login" && b.contains("require_session")));
    }

    #[test]
    fn change_password_is_a_gated_command_in_auth_rs() {
        // P1-89: it is not in OPEN_COMMANDS, so the first audit test already
        // enforces the check; this pins that it exists and is gated.
        assert!(!OPEN_COMMANDS.contains(&"change_password"));
        let auth = include_str!("auth.rs");
        let found = commands_in(auth).into_iter().find(|(n, _)| n == "change_password");
        let (_, body) = found.expect("change_password command exists in auth.rs");
        assert!(body.contains("require_session(&session)?"));
        // The user comes from the session: no user id parameter.
        assert!(!body.contains("user_id: String"));
    }

    #[test]
    fn login_and_checkout_recheck_the_license_by_different_paths() {
        // P4-13: two re-verification points beyond startup, each its own code path.
        let find = |source: &str, name: &str| {
            commands_in(source)
                .into_iter()
                .find(|(n, _)| n == name)
                .unwrap_or_else(|| panic!("command {name} exists"))
                .1
        };
        let login = find(include_str!("auth.rs"), "login");
        let checkout = find(include_str!("pos.rs"), "checkout");
        assert!(login.contains("recheck_at_login("));
        assert!(!login.contains("recheck_at_checkout("));
        assert!(checkout.contains("recheck_at_checkout("));
        assert!(!checkout.contains("recheck_at_login("));
    }

    #[test]
    fn the_registered_handlers_are_exactly_the_audited_commands() {
        // P4-33. `lib.rs` lists what the window can call. A command that is registered but missing from
        // the audited sources (or the reverse) would escape the two gate tests above.
        let lib = include_str!("../lib.rs");
        let start = lib.find("generate_handler![").expect("lib.rs registers handlers");
        let list = &lib[start..lib[start..].find("])").map(|n| start + n).expect("the handler list ends")];
        let mut registered: Vec<String> = list
            .lines()
            .filter_map(|line| line.trim().strip_prefix("commands::"))
            .map(|rest| rest.trim_end_matches(',').trim().to_string())
            .collect();
        let mut audited: Vec<String> = Vec::new();
        for (file, source) in SOURCES {
            let module = file.trim_end_matches(".rs");
            for (name, _) in commands_in(source) {
                audited.push(format!("{module}::{name}"));
            }
        }
        registered.sort();
        audited.sort();
        let mut dupes = registered.clone();
        dupes.dedup();
        assert_eq!(dupes.len(), registered.len(), "a handler is registered twice");
        assert_eq!(registered, audited, "registered handlers and audited commands differ");
    }
}
