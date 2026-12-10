> **Working rule:** build only, do not compile in chat; the owner compiles after the build. See `docs/MAIN_RULES.md`.

# NATRA — Restaurant Management

A local-first restaurant management system for waiters, POS sales, items, raw materials, expenses and financial
reports. **Tauri** desktop app (Rust backend, vanilla JS/HTML/CSS frontend) on a local **SQLite** database. Optional
cloud sync between a restaurant's computers goes through a PostgreSQL database; each computer needs an activation key.

## Status
🚧 In active development, built step by step. Phases 1-4 and most of phase 5 are written; tasks marked `[~]` in
`docs/TASK_BREAKDOWN.md` are written but not yet compiled or run by the owner. Progress and the next task:
`docs/PROGRESS.md`. The licensing website is a separate project (track W in the task list) and is not in this repository.

## Core concepts
- **Waiters** are registered and selected during POS sales.
- **Items** are either **Ready-Made** (registered purchase cost and selling price) or **Cookable** (selling price only;
  costs come from raw materials).
- Every POS sale calculates quantities, sales value and the waiter's receivable automatically. Sales are never hard-deleted:
  a mistake is a **reversal**.
- **Raw material purchases** and **other expenses** are recorded separately. Months of raw materials can be **closed**
  (opening/closing stock), after which that month's figures are frozen.
- **Profit = Sales − Ready-Made Costs − Raw-Material Costs − Other Expenses.**
- The **Dashboard** and **Reports** show sales, costs, profit, waiter receivables, product performance, sales mix, cash flow.
- Money is stored as **integer minor units** (no floating-point rounding); ids are **UUIDs** so several computers can create
  records offline without clashing.
- First launch: activate the computer (license), create the administrator, then credential login.

## Tech stack
- **Frontend:** vanilla JS, HTML, CSS, no framework, strict CSP (no inline script/style, no `eval`, no network calls from the page).
- **Backend:** Rust, Tauri commands in `src-tauri/src/commands/`, business rules in `services/`.
- **Local database:** SQLite, migrations in `migrations/` plus Rust data migrations in `src-tauri/src/database/`.
- **Cloud (optional):** PostgreSQL, scripts in `postgres/`, driven by the `sync/` module. Hosted on Raff (see `docs/OFFLINE_SYNC_PLAN.md`).
- **Licensing:** Ed25519-signed activation keys, `license/` module, format in `docs/LICENSE_FORMAT.md`.

## Project structure
```
src/                    frontend shipped inside the app (index.html, css/, js/{pages,components,auth,utils}, assets/)
public/assets/icons/    native OS icons read at build time (not bundled into the webview)
src-tauri/src/
  commands/             Tauri commands (the only entry points from the UI; most require a logged-in session)
  services/             business logic: sales, waiters, inventory, raw materials, month closing, reports, auth, settings
  models/  money.rs  ids.rs  errors.rs  session.rs
  database/             connection, migrations runner, UUID + money data migrations, pre-migration backup
  sync/                 outbox, push/pull cycle, retry, Postgres transport, retention, storage monitor, join device
  license/              key verification, machine code, activation, approval check, gate
  backup/               daily local backup (Excel) and daily transaction archive (XLSX/PDF)
  supervise.rs          restarts background loops after a panic (docs/PANIC_POLICY.md)
migrations/             local SQLite schema history (001-036)
postgres/               cloud schema 001-027, tests/, ops/ (read-only backup role)
scripts/                check.ps1 (the local gate), Node tests and guards, DB tools, backup_cloud.ps1, restore_drill.ps1
sample/                 small sample database + fingerprint (regenerate: scripts/make_sample_db.py)
docs/                   plans, decisions, audits, guides (list below)
tests/                  license test vectors shared with the website
```

> **Asset locations, and why there are two:** `tauri.conf.json` sets `frontendDist: "../src"`, so only files under `src/` ship
> inside the running app; `public/` is never bundled into the webview.
> - `public/assets/icons/`: native OS icon files (`.ico`, installer PNGs) read by the Tauri CLI at *build time* via
>   `bundle.icon`. Never referenced from JS/HTML.
> - `src/assets/`: anything the UI loads at runtime (the login/setup logo, the favicon), referenced like `../assets/logo.svg`.
>
> Regenerating the app icon: update `public/assets/icons/`. Changing the in-app logo: update `src/assets/`.

## Setup (Windows development PC)
Needs: Node.js 22, the Rust stable toolchain (MSVC), and the WebView2 runtime (already on Windows 10/11). For Python-based
tools: Python 3.
```powershell
npm install
npm run dev            # runs the app with hot reload
.\scripts\check.ps1    # the local gate: JS syntax + tests + guards, cargo test, clippy  (add -Build for the installer build)
npm run build          # the installer (also what the release workflow does)
```
There is no CI until the project goes on GitHub (`docs/GIT_WORKFLOW.md`), so `check.ps1` is the gate: run it after each batch of
changes and paste only the last ~30 lines of `check-output.txt` when something fails.

**Where the data is:** `%APPDATA%\com.natratech.restaurant\` holds `natra.db`, `backups\` (daily Excel backups and the copy made
before any upgrade of an existing database) and the transaction archives (the Archives page). Back this folder up.

## Sync between computers (optional)
Each computer works fully offline on its own SQLite file and queues every change in an outbox; when sync is on it pushes the outbox
to the shared PostgreSQL database and pulls what the others did. One restaurant account is shared by all its computers.
1. **Cloud database (owner, once):** create the PostgreSQL database, run `postgres/001` to `027` in order with `psql` as the database
   owner, run `009_roles.sql` with the app password given on the command line, and keep the Raff CA certificate. Never use the owner
   account in the app. Details and the rules each file enforces: `docs/OFFLINE_SYNC_PLAN.md`, `docs/SYNC_PAYLOADS.md`.
   Tests: `postgres/tests/` (run against a scratch database, never the live one).
2. **First computer:** Settings > Sync: host, port, database, the `natra_app` user, its password and the CA file, then test the
   connection. The password goes into the Windows credential store, never into SQLite, logs or exports.
3. **More computers:** on a fresh install choose *Join existing restaurant* and enter the encrypted setup code made on the first
   computer (Settings > Sync > Create setup code), with its passphrase.
4. The header badge and Settings > Sync show the state (offline, retrying, database out of date, storage near the 2 GB limit...).
   The app needs schema version **27** (`REQUIRED_SCHEMA_VERSION`); apply any newer `postgres/NNN` file before using a newer build.
   Old log rows are compacted once a day automatically.

## Licensing
Each computer needs an activation key tied to its machine code.
1. On the activation screen the app shows the **machine code**. Send a license request (online from the screen, or save the request file).
2. The owner approves it on the licensing website, which signs a key.
3. Press *Check approval* (also checked automatically), or paste/import the key file. The app verifies the signature, the machine code,
   the expiry and the clock, then unlocks. A key that is tampered with, for another computer, or expired locks the app.
4. Settings > License shows the status and expiry. Format and rules: `docs/LICENSE_FORMAT.md`. The signing key never leaves the owner.

## Backups
- **Local, automatic:** a daily Excel backup and a daily transaction archive in the data folder (switch in Settings), and a copy of the database
  before every schema upgrade.
- **Cloud, owner's PC:** Raff keeps only 3 days, so `scripts/backup_cloud.ps1` makes a daily verified `pg_dump` into two places and
  `scripts/restore_drill.ps1` proves a dump restores. Setup, schedule and restore: `docs/CLOUD_BACKUP.md`.

## Security notes
Strict CSP; every dynamic value is escaped (audit: `docs/INNERHTML_AUDIT.md`); secrets never reach SQLite, logs, the screen or exports
(`docs/SECRETS_AUDIT.md`, guard `scripts/check_secrets.mjs`); the cloud role can only call the sync functions, rules (closed months,
settle once, reversals, no hard deletes) live in the database (`docs/TENANT_AUDIT.md`).

## Documentation map
| Need | File |
|---|---|
| Working rules, next task | `docs/MAIN_RULES.md`, `docs/PROGRESS.md`, `docs/TASK_BREAKDOWN.md`, `docs/SESSION_PLAN.md` |
| Design and decisions | `docs/OFFLINE_SYNC_PLAN.md`, `docs/DECISIONS.md`, `docs/PANIC_POLICY.md`, `docs/HARD_DELETES.md` |
| Sync and cloud | `docs/SYNC_PAYLOADS.md`, `docs/TENANT_AUDIT.md`, `docs/CLOUD_BACKUP.md` |
| Licensing | `docs/LICENSE_FORMAT.md`, `docs/WEBSITE_INTEGRATION.md` (the website side) |
| Security | `docs/CSP_DRAFT.md`, `docs/INNERHTML_AUDIT.md`, `docs/SECRETS_AUDIT.md` |
| Testing and speed | `docs/BASELINE.md`, `docs/PERFORMANCE.md` |
| Updating an installed app | `docs/UPDATE_PATH.md` |
| Git | `docs/GIT_WORKFLOW.md` |

## License
MIT
