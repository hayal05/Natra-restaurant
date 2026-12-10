# SECRETS AUDIT (P5-04)

Question: does any secret appear in logs, settings returned to the screen, or exports/backups?
Method: grep audit of `src-tauri/src`, `src/js`, `migrations`, `scripts` + the guard `scripts/check_secrets.mjs` (in `check.ps1`).
Result: **no leak found.** One hardening fix (below). Nothing here needed a compiler.

| Secret | Where it lives | Why it cannot leak |
|---|---|---|
| Sync database password | OS credential store (`sync/credentials.rs`, keyring) | Not a SQLite column (`034` dropped `turso_auth_token`; `check_secrets` rejects any new secret-looking column). `SyncConfigStatus` reports only `has_password`. `join::JoinInput` has no `Debug`; `SetupPayload` has a hiding `Debug` and never reaches a command (guarded). Errors from `describe_error` / `explain_connect_error` carry the server text only, never the password. |
| User password | bcrypt hash in `users.password_hash` | `User.password_hash` is `#[serde(skip_serializing)]` (guarded). Backups/exports never read `users` (guarded). The hash travels only inside the sync payload by design (rule `023`), never the plain password. |
| License status token (request ticket) | `<app_data>/license_request.json` | `RequestSent` returns only the request id; the token never goes to the screen. **FIX:** `Ticket` used `derive(Debug)`; it now has a manual `Debug` that prints `<hidden>` (+ unit test). |
| License key | `license` store file | The screen gets `ActivationStatus` (facts of a verified key) and `CheckResult` (no key). The key is not logged. |
| Signing key | Owner side only | None committed. The only seed in the repo is the public throwaway TEST seed in `scripts/gen_license_vectors.py` / `tests/license_vectors.json` (labelled). |

## Logs (all 13 `eprintln!/println!` in production code, plus `console.*`)
Checked one by one: they print fixed text, a count, a path, or an error string. None prints a config, ticket, password or key. Frontend: the only `console` call is `console.debug("[license] auto-check: ...")` with a status line; browser storage is used only for the POS "print prompt" on/off switch.

## Exports / backups
- Excel/PDF exports and the sales archive read items, categories, waiters, raw materials, sales, expenses only. No `users`, no settings secrets.
- The pre-migration copy and the backup are copies of `natra.db`: they contain the bcrypt hashes (needed for login) but no sync password, no token, no license ticket. Treat a backup like the database itself.

## Manual check (yours, 5 minutes)
1. Run the app, save a Sync connection, open Settings -> Sync: only "password saved" is shown.
2. Search the whole app-data folder (and a backup) for your sync password: `Select-String -Path "$env:APPDATA\\*" -Pattern "<password>" -Recurse` finds nothing.
3. Run `.\scripts\check.ps1`; the "Secrets check" step must be green.
