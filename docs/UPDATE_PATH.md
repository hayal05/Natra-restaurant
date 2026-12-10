# UPDATE PATH (P5-18): installing a newer build over an older one keeps the data

## Why the data survives
- All data is in `%APPDATA%\com.natratech.restaurant\` (`natra.db` + `-wal`/`-shm`, `backups\`, archives, `license.dat`,
  `last_seen.dat`, `license_request.json`, `license.revoked`, `sync-ca.pem`). The installer replaces only the program folder.
  Guard: `scripts/check_update_path.mjs` fails if Rust code uses `current_exe` / `resource_dir` / `current_dir`.
- The sync password is in the Windows credential store (service "NATRA Restaurant"), also outside the program folder.
- The folder name, the Windows uninstall entry and the MSI upgrade code all come from the identifier `com.natratech.restaurant`.
  It must never change (guarded). The machine code does not depend on the install path, so licenses stay valid.
- On the first start of a newer build, pending migrations run after a consistent safety copy
  (`backups\pre-migration-<time>.db`, newest 10 kept). A failed migration rolls back and the app stops instead of running half-migrated.
- NEW in P5-18: an OLDER build started on data a NEWER build already changed is refused (`newer data: ...`), before any
  copy or change. Without this an old build would silently run on a schema it does not understand.
- NEW in P5-18: a refused or failed start writes the reason to `startup-error.txt` in the data folder (a release build has no console).

## Versions
Bump the SAME version in `package.json`, `src-tauri/Cargo.toml` and `src-tauri/tauri.conf.json`, then tag `vX.Y.Z`.
`scripts/check_update_path.mjs` (in `check.ps1`) checks they agree; the release workflow also checks the tag.
An installer with the same or a lower version than the installed one is not an upgrade.

## Tests written (not compiled; run `cargo test`)
`src-tauri/src/database/update_path_tests.rs`: older data (first 16 migrations) opened by the full build keeps its rows and gets
exactly one safety copy; a restart makes no second copy; the copy holds the old schema; a database with an unknown migration
name is refused byte for byte untouched with no copy; the guard ignores new and ordinary databases.

## Manual check (the owner's, needs Windows and two installers)
1. Build installer A (`0.1.0`), install it on a clean PC, activate, create the administrator, make 2 sales, one expense, one purchase.
   Note the dashboard totals and the number of rows in Archives.
2. Close the app. Bump all three versions to `0.1.1` (any visible change is fine), build installer B.
3. Run B over A (do not uninstall first). Expect: no activation screen, login works, same totals, same waiters/items,
   the license page still shows the old expiry. `backups\` has one new `pre-migration-*.db` only if B added a migration.
4. Start B twice more: no new `pre-migration` copy.
5. Downgrade test: install A again over B. Expect the app to refuse to start only if B added a migration; then
   `startup-error.txt` says `newer data`, and the data file is unchanged. (If B added no migration, A simply runs.)
6. Use ONE installer type on all restaurant PCs (see DECISIONS D5). Do not install MSI over NSIS or the reverse.
7. Uninstall B from Windows Settings and tick nothing about deleting app data: the data folder must still exist.
