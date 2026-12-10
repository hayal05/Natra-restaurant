# NATRA — Offline-First Multi-User Sync: Modification Plan

Status: **proposal** (nothing in this plan is implemented yet).
Date: 2026-12-08
Working checklists: `IMPLEMENTATION_TASKS.md` (phases) and `TASK_BREAKDOWN.md` (very small tasks), `SESSION_PLAN.md` (27 chat-sized sessions), `PROGRESS.md` (handoff note).

## 1. Goal

Turn NATRA into an offline-first, multi-user restaurant management app:

- Every device works fully offline against its local SQLite database.
- When online, devices sync in the background through a shared PostgreSQL database.
- All existing features (POS, waiters, items, raw materials, expenses, month closing,
  reports, dashboard, backups/archives) keep working.

## 2. Decisions made

| Topic | Decision |
|---|---|
| Architecture | Option A: local SQLite + outbox + shared cloud database |
| Cloud database | Raff Managed PostgreSQL (free plan: 1 vCPU, 1 GB RAM, 2 GB storage, us-east) |
| Connectivity | Public access is set to "Anywhere" (verified in the Raff console); connection from Render works |
| Connection model | **Direct connection from the app** (no API server for now) |
| Endpoint | Pooled port (6543) by default; direct port (5432) as fallback |
| Scope | One restaurant, several devices. `restaurant_id` is added anyway so growing later needs no rewrite |
| Users | **Simplified: one shared restaurant account** (single username/password on every device); multi-user roles deferred (Section 16) |
| Licensing | Per-device activation key: signed (Ed25519), machine-bound, verified offline in Rust (see Section 14) |
| Approach | **Modify the existing code step by step** (keep services, tests and business rules); replace only the `sync/` module |

## 3. Security rules for the direct-connection setup

1. The app uses a dedicated restricted Raff user (e.g. `natra_app`, read-write). **Never** the owner account (`raffadmin`).
2. Schema changes are run by the owner in the Raff SQL console, never by the app.
3. The app calls Postgres functions (`push_changes`, `pull_changes`) instead of raw table writes; business rules live in those functions and triggers (closed months reject late purchases, settlement is idempotent, finalized financials cannot be edited, history cannot be deleted).
4. The password is stored in the OS credential store (`keyring` crate), **not** in the `settings` table, and is never returned to the frontend.
5. TLS is required and certificate-verified (import the Raff CA certificate; never disable verification).
6. Use a long random password. With "Anywhere" access and no IP allowlist, the password is the only barrier. Add an IP allowlist if restaurants get fixed IPs.
7. Raff keeps only 3 days of nightly backups: schedule an additional `pg_dump` elsewhere.
8. Known limit: roles are enforced in the app and in database functions, but every device shares one database login. If per-person enforcement becomes necessary, move to the API option (Section 9).

## 4. Phase 1 — Foundation (local only, no network)

Do this first; it is needed for any sync design.

1. **UUID primary keys** (or device-prefixed IDs) on all syncable tables, replacing integer auto-increment IDs. Convert one table at a time, starting with `waiters`, then items/categories, raw materials, expenses, sales and sale items.
2. **Integer money** (minor units, e.g. santim/cents) instead of `f64` for prices, costs, totals and reports.
3. **Sync columns** on syncable tables: `restaurant_id`, `device_id`, `updated_at`, `deleted_at` (soft delete).
4. **Outbox wired into every write.** `sync::queue::enqueue` exists but is never called by any service today.
5. **Backend session.** Keep the logged-in state in Tauri managed state after `login` and require it for every command except activation and login (so the UI is no longer the only gate). With one shared account there are no per-role checks for now; `sales.user_id` comes from the session, not from the request (`pos.js` currently sends `user_id`). Keep the `role` column and `restaurant_id` so roles can be added later without a migration.
6. **Local database migration** that converts existing databases to the new schema without data loss.
7. **Activation gate** (Section 14): licensing state in Tauri managed state; every command except `activation_status` and `activate` refuses to run without a valid license. Built together with the sessions/roles work in item 5.
8. **Frontend:** update `api.js` and pages for UUID ids and money formatting; role-based screens (cashier sees POS only; owner sees everything).

Working rule: after every step `cargo test` must pass. Update the existing 84 tests rather than discarding them.

## 5. Phase 2 — Postgres schema (SQL run in the Raff console)

- Tables mirroring the local schema, plus `change_log` with a global `seq`.
- Restricted role `natra_app`; no DDL, no direct table writes where avoidable.
- Functions: `push_changes(batch)`, `pull_changes(since_seq)`, `schema_version()`.
- Triggers/rules for the shared-state cases (Section 7).
- Keep the SQL plain and portable (the console shows PostgreSQL 19.0; vendor pages mention 14–16).

## 6. Phase 3 — Sync client and UI

- Replace `sync/turso.rs` (a no-op stub) and the `libsql` dependency with a `tokio-postgres` client using `rustls`.
- Put sync behind a small `push` / `pull` trait so a future API client is a drop-in replacement.
- Connect, sync in one batched transaction, disconnect (latency to us-east is high; avoid chatty queries).
- Avoid prepared statements / session settings on the pooled endpoint; fall back to the direct port if needed.
- Check `schema_version` at sync time and refuse to sync if the app is too old.
- **Settings → Sync screen (owner only, requires password re-entry):** host, port, database, user, password (hidden), SSL mode, CA certificate import, "Test connection", "Save", "Clear".
- Setup-code export/import (encrypted by a passphrase) so other devices don't need retyping.
- UI: online/offline indicator, last sync time, pending/failed queue counts, "credentials rejected" message.

## 7. Conflict rules (decide before writing sync code)

| Data | Rule |
|---|---|
| Sales, sale items, purchases, expenses | Append-only; merge by UUID, idempotent retries |
| Sale reversal | Idempotent flag; first reversal wins; 24-hour window enforced by the database function |
| Waiter settlement | Applied once per receivable; second attempt is a no-op |
| Month closing | A closed month rejects late purchases; "closed" beats "open" |
| Item prices / master data | Last write wins; server `seq` is the tiebreaker (device clocks are not trusted) |
| Deletes | Soft delete (`deleted_at`), never hard delete |

## 8. Phase 4 — Hardening

- Tests: long offline periods, interrupted syncs, duplicate pushes, clock skew, two devices settling/closing at once.
- Retention job (archive old sales; prune `change_log` once all devices pass a cursor) so the 2 GB does not fill.
- Add extra backups (Section 3, item 7).

## 9. Alternative: API on Render (later, if needed)

If staff must never be able to reach the database, or per-person roles must be enforced server-side, run a small axum API (e.g. on Render) that is the only holder of the connection string, with per-user login and revocable devices. Roughly +1,000–1,500 lines. Check Render's current free-tier idle behavior before choosing a plan.

## 10. Estimated size (rough)

Current code: about 5,800 lines Rust, 3,700 JS, 490 SQL migrations.

| Phase | Added | Removed / rewritten |
|---|---|---|
| 1 Foundation | 1,800–2,800 | 1,000–1,800 |
| 2 Postgres SQL | 500–800 | ~0 |
| 3 Sync client + UI | 1,400–2,200 | 600–800 |
| 4 Tests / hardening | 1,000–1,800 | 100–300 |
| **Total** | **~4,700–7,600** | **~1,700–2,900** |

## 11. Modify vs. rewrite

Modify in place: keeps the 84 tests as a safety net, preserves business logic that is already correct, avoids two diverging code paths, and keeps data migration simple.
Replace only: the `sync/` module, the Turso settings fields, and the `libsql` dependency. If the reports code proves too tangled with float money, rewrite that part case by case.

## 12. Other fixes from the project review (do alongside)

- Add `package-lock.json` (CI runs `npm ci`) and a `.gitignore`.
- Set a strict Content Security Policy (currently `csp: null`) and audit every `innerHTML` that interpolates data.
- Stop returning the Turso token to the frontend (removed entirely with Turso).
- Raise the minimum password length; return an error instead of `unreachable!` for unknown sync operations.
- Note that `panic = "abort"` in release builds disables the poisoned-mutex recovery in `Db::lock`.

## 13. Open items

- Confirm that the read-write Raff managed user cannot create or drop tables.
- Confirm the Raff CA certificate and how to import it.
- Run a connection test from a normal home/restaurant network (not only from Render).

## 14. Device activation keys (licensing)

Goal: the app does nothing useful just by installing the setup; each device needs its own activation key.

### Design
- **Signed keys, verified offline.** Keys are signed with an Ed25519 **private key that only the owner holds**. The app embeds only the **public key**, so it can verify a key but cannot create one. Offline verification means a restaurant is never locked out by an internet outage.
- **One key per device.** The activation screen shows a **machine code** (derived from a hardware fingerprint, e.g. the `machine-uid` crate, hashed). The customer sends the code; the owner signs a key for it. The key only validates on that machine. Because each key is bound to one machine, no device registry is needed for counting devices.
- **License payload (signed):** license id, machine code, customer/restaurant name, issued date, optional expiry date, optional feature flags.
- **Flow:** install -> activation screen -> enter key -> verify signature + machine code + expiry -> then first-run admin setup or login.
- **Gate in Rust, not the UI.** The frontend can be bypassed. Every Tauri command except `activation_status` and `activate` returns an error without a valid license in managed state.
- **Re-verified on every launch,** and at several points (not one obvious `is_licensed()` function). Editing the SQLite file to say "activated" must have no effect: the stored license is a signed blob that is re-verified.
- **Clock rollback:** store the latest time seen; a clock set backwards past it is treated as tampering. If an expiry is used, allow a short offline grace period.

### Optional online checks (when syncing)
- A `licenses` table in Postgres (license id, machine code, revoked flag, expiry). During sync the app checks it, so a revoked or renewed license takes effect on the next sync. Offline devices keep working until their own expiry.
- Sync functions may refuse unknown or revoked license ids.

### Key generator tool (separate from the app)
- A small CLI (~150 lines) run only on the owner's computer: `keygen <machine-code> <customer> [--expires YYYY-MM-DD]` prints the activation key.
- **Never** commit the private key or the tool's key file to the repo, the zip, or CI. Back it up securely: losing it means no new keys for installed apps; a leak means anyone can mint keys. Recovery in either case is shipping a new public key in a new release.
- If GitHub Actions builds the installer, the **public** key goes in as a build constant only.

### Honest limits
No desktop licensing is unbreakable; a determined person with a debugger can patch the binary. Realistic goals: stop casual copying/sharing of the installer, tie each key to a device and customer, and make piracy inconvenient. Keep checks in compiled Rust and do not over-invest beyond that.

### Size and tests
- ~400-700 lines in the app (verification, state, gate, machine code, activation screen) + ~150 for the key generator.
- Tests: valid key, tampered key, wrong machine, expired key, clock rollback, commands blocked when unlicensed.
- Phase placement: Phase 1, alongside sessions and roles.
- Open item: choose the expiry policy (perpetual vs. yearly renewal keys).

## 15. License requests and issuing through the official website

Decision: customers request and receive keys through the owner's website instead of a manual chat/email flow.

### Customer flow
1. The app's activation screen shows the machine code and a **"Request activation key"** button that opens the website page with the machine code pre-filled (a copy/paste fallback stays for offline devices).
2. The customer enters restaurant name and contact details; the site validates the machine-code format, applies a captcha and rate limit, and stores a request (status `pending`).
3. Payment/approval happens (manual approval first; payment-webhook approval later).
4. The site signs the license and shows/sends the activation key. The customer pastes it into the app (or imports the key file). Verification is offline.

### Where the signing key lives (the main risk)
Moving issuing onto a server means the **private signing key is on an internet-facing machine**. If that server is compromised, the attacker can mint unlimited valid keys, and recovery requires shipping a new public key in a new app release. Rules:
- The private key is a host **secret** (environment/secret store), never in the repo, the frontend, logs, backups of the web app, or chat. If the host offers a managed key service that can sign with Ed25519, prefer it so the key can never be read out (verify support before relying on it).
- Prefer a **semi-automatic** start: the site only records requests; signing happens in an **admin-only** page behind your login with 2FA. Automatic signing after a verified payment webhook comes later.
- Put signing in one small isolated endpoint/service, separate from the public request form.
- Add limits: one key per approved request id (idempotent), a daily cap on issued keys, and an alert/notification on every issue.
- Keep an **audit log** (license id, machine code, customer, issued by, time) and the customer log from Section 14.
- Webhooks must verify the payment provider's signature before anything is issued.
- HTTPS only; sanitize every input; never echo secrets in errors.

### Format and compatibility
- The website and the app must agree exactly on the license format. Define it once in a spec: `base64url(payload_json) + "." + base64url(ed25519_signature)`, where the signature covers the exact payload bytes, and the payload includes `v` (format version), `kid` (signing key id), license id, machine code, customer, issued-at and optional expiry.
- The app embeds **one or more public keys by `kid`**, so the signing key can be rotated without invalidating every installed device.
- If the website is not Rust, use a well-reviewed Ed25519 library in its language and add cross-language test vectors (a few known payload/signature pairs checked by both the app tests and the site tests).

### Revocation and renewals
- Website writes to a `licenses` table in the Raff Postgres using a **separate restricted role** (e.g. `natra_licensing`) that can touch only license tables; the app's `natra_app` role can read only the revoked/expiry status for its own license id.
- Revoke = set the flag; it takes effect when the device next syncs. Renewal = issue a new key with a later expiry for the same machine code.
- Replacement device = new request with the new machine code; enforce the transfer policy using the audit log.

### Admin panel (website side)
List of requests (pending/approved/rejected), approve -> sign -> send, revoke, renew, search by customer or machine code, export the log.

### Size
- App: request button and deep link, key import, license status page (small, on top of Section 14).
- Website: request form, admin panel, signing endpoint, `licenses` table access: roughly 500-900 lines depending on the website's stack, plus test vectors.

### Open items
- Website stack and hosting (decides the signing library and where secrets live).
- Payment provider and whether approval is manual or webhook-based.
- Preferred contact channel shown to customers.
- Expiry policy (perpetual vs. yearly renewal).

### 15a. Decision: customers only request; the website admin approves

- Customers can **only submit a request**. There is no public endpoint that signs anything; signing is reachable only from the admin session after an explicit Approve click.
- **Request:** the form creates a request id plus a long random **status token**. The customer uses them (link on the confirmation page and by email if given) to check status: `pending`, `approved` (shows the key with Copy/Download), or `rejected` (shows the reason). The key is never put in a URL.
- **Admin review** (login + 2FA). Before approving, the admin checks: machine code is well-formed; it has no active license already (duplicates/transfers follow the transfer policy); restaurant and contact details look real; payment is confirmed (a manual "paid" field at first). Then Approve (sign, store, record in audit log) or Reject (with reason).
- **Delivery after approval:** status page and/or email. Optional: the app's "Check approval" button fetches the key by request id + token when the device is online, so the customer doesn't have to copy it manually.
- **Controls:** rate limit and captcha on the request form; limit pending requests per machine code and per IP; status-token checks are rate limited and tokens expire after a period; admin actions are audit-logged and notify the owner; approving the same request twice returns the same key (idempotent).

### 15b. "Check approval" button in the app (included)

Decision: the activation screen includes a **Check approval** button so an online device can fetch its approved key without copy/paste.

**App flow**
1. **Request activation key** sends the request straight from the app to the website API (machine code, restaurant name, contact). The website returns a `request_id` and a `status_token`; the app stores them locally and shows "Request sent, waiting for approval". Fallback: if the request was made on the website, the customer pastes the `request_id` + `status_token` shown there.
2. **Check approval** calls the status endpoint with `request_id`, `status_token` and the machine code. Results shown to the user:
   - `pending`: "Still waiting for approval."
   - `approved`: the response carries the signed license; the app **verifies it locally** (signature, machine code, expiry, `kid`) before saving and unlocking. The server's reply is never trusted on its own.
   - `rejected`: shows the admin's reason and offers to send a new request.
   - expired/unknown: one generic message (the server answers identically for unknown ids, to prevent guessing).
   - offline/network error: "No internet; paste the key manually instead." Manual key entry and key-file import always remain available.
3. Optional auto-check: while the activation screen is open, check every few minutes (with a minimum interval), and stop after activation. The button always works on demand.
4. After successful activation the stored request id/token are deleted.

**Website API contract (public, minimal)**
- `POST /api/license/requests` -> `{request_id, status_token}`. Validates machine-code format, captcha/rate limit, per-machine and per-IP pending limits.
- `POST /api/license/status` with `{request_id, status_token, machine_code}` -> `{status, license?, reason?}`. Constant-time token comparison; rate limited by IP and by request id; tokens are long random values stored hashed, and expire.
- No endpoint signs or approves; approval stays in the authenticated admin panel (15a).

**App-side safeguards**
- The website base URL is a compiled-in constant, not a user-editable setting; HTTPS with normal certificate verification; request timeouts and a response size limit.
- The license in the response is treated as untrusted input until verification passes.
- Errors never reveal whether a request id exists.

**Size and tests**
- App: about 150-250 lines (client, state, activation-screen states) on top of Sections 14/15.
- Website: the two endpoints above (included in the 500-900 line estimate).
- Tests: approved/pending/rejected/expired responses, tampered license in an approved response, license for a different machine, network failure, repeated checks hitting the rate limit.

## 16. Users within one restaurant (simplified: one shared account)

Decision: for now every person in the restaurant logs in with the **same single username and password** (the restaurant account). No per-person users, roles or user-management screen.

### How it works
- The first device runs *New restaurant*: activation, then the existing first-run setup creates the one account (`initialize_admin`, role `admin`).
- Other devices run *Join existing restaurant*: after activation, enter the sync connection (or import the setup code), run an initial pull that downloads the account row, then log in with the shared credentials. `initialize_admin` must never run on a joining device.
- The account is one synced row in `users` (with `restaurant_id`). Login works offline on every device against the synced bcrypt hash.
- **Change password:** requires the current password; the new hash syncs, and other devices pick it up at their next sync (an offline device keeps accepting the old password until it syncs).
- Failed-login counters and `locked_until` stay local to each device and are excluded from sync.
- Keep the `users.role` column, `restaurant_id` and the UUID/sync columns, so per-person accounts and roles can be added later without a schema rewrite.

### Consequences to accept
- **Everyone has full access,** including reports, profit, settings, month closing and sale reversals. Backend commands cannot distinguish a cashier from the owner.
- **No per-person audit trail:** every sale is attributed to the shared account. Waiters are still recorded on each sale, which covers who served it but not who rang it.
- **Cannot revoke one person:** removing someone's access means changing the shared password on every device (offline devices only pick it up after syncing).
- **Sync settings are reachable by anyone logged in.** The database password is never shown (it lives in the OS credential store), but anyone could clear or replace the sync configuration. Optional mitigation: ask for the account password again on Settings -> Sync and on key-license pages.
- Password hashes are in the cloud database and each device's SQLite; protect the database credentials (Section 3) and require a longer password (Section 12).

### Optional low-cost add-on (not included unless requested)
A single **owner PIN** that gates a few sensitive screens/actions (reports/profit, settings, reversals, month closing), without creating per-person accounts.

### Deferred: full multi-user design
Admin/manager/cashier roles, a Users screen (add, edit role, reset password, deactivate; never hard-delete), unique usernames per restaurant, last-admin protection, forced password change, and role checks in Rust commands and sync functions. Revisit when per-person accountability or access control is needed.

### Size and tests
Roughly 100-200 lines (join-device flow, change-password, session gate) instead of 300-500. Tests: login offline on a second device after pull, joining without creating a second admin, password change propagating, lockout per device, commands blocked when logged out.
