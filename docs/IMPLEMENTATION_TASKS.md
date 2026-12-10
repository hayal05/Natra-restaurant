# NATRA — Implementation Phases and Tasks

Companion to `OFFLINE_SYNC_PLAN.md` (the decisions and design). This file is the working checklist.
Estimates are rough, for one developer; they are ranges, not promises.

## Decisions this plan assumes

- Offline-first: local SQLite on every device, background sync to Raff PostgreSQL by direct connection.
- One shared restaurant account (no per-person users or roles for now).
- Per-device activation keys: signed, machine-bound, verified offline; requested from the app, approved by the website admin; "Check approval" button in the app.
- Modify existing code step by step (keep services and tests); replace only `sync/`.
- UUID primary keys, integer money, soft deletes, `restaurant_id` on syncable tables.

## Overview

| Phase | Name | Est. | Depends on |
|---|---|---|---|
| 0 | Prep and safety net | 1-2 days | none |
| 1 | Local foundation (UUID, money, sync columns, outbox, session gate) | 2-3 weeks | 0 |
| 2 | PostgreSQL schema and sync functions | ~1 week | 1.8 (payload format) |
| 3 | Sync client and Settings -> Sync | ~2 weeks | 1, 2 |
| 4 | Licensing in the app | 1-1.5 weeks | 1.9 (session gate) |
| W | Website: requests, admin approval, signing (separate project, parallel) | 1-2 weeks | license format spec (4.1) |
| 5 | Hardening, security fixes, packaging, pilot | 1-2 weeks | 3, 4, W |

Rough total: 8-12 weeks solo; Phase 2, Phase 4 and Track W can overlap with other work.

Milestones: **M1** app runs locally on UUIDs + integer money with all tests green. **M2** two devices sync through Postgres. **M3** installs require a valid activation key. **M4** pilot restaurant live.

Working rules for every phase: small commits; `cargo test` green after each step; update (not delete) existing tests; no secrets in the repo, the zip or chat.

---

## Phase 0 — Prep and safety net (1-2 days)

- [ ] Create a branch (e.g. `offline-sync`) and tag the current state as the baseline.
- [ ] Add `.gitignore` (`node_modules/`, `src-tauri/target/`, local DB files, key files).
- [ ] Generate and commit `package-lock.json` so CI `npm ci` works; confirm `build-windows.yml` and `release.yml` pass.
- [ ] Run `cargo test` and record the baseline (84 tests). Fix anything already failing.
- [ ] Create a **sample database** with realistic data (waiters, items, sales, purchases, closed months) for migration testing later.
- [ ] Start the frontend `innerHTML` audit list (62 uses) and set a strict CSP; fix what breaks (finish in Phase 5).
- [ ] Decide open items: expiry policy (perpetual vs yearly), owner PIN (yes/no), contact channel on the activation screen, website stack/hosting.
- [ ] Spin up a **scratch PostgreSQL** (local Docker or a separate schema) for development; never test against the real restaurant database.

**Done when:** CI is green on the branch and a baseline sample DB exists.

## Phase 1 — Local foundation (2-3 weeks)

SQLite cannot change a primary-key type in place, so each table is converted with the rebuild pattern: create new table, copy rows with generated UUIDs, remap foreign keys, drop old, rename. Extend `database/migrations.rs` and add numbered migrations (014+).

### 1.1 Conventions
- [ ] Choose ID format (UUIDv7 recommended for index locality) and add a generator helper.
- [ ] Define the standard sync columns: `restaurant_id`, `device_id`, `updated_at`, `deleted_at`.
- [ ] Add a `device_id` generated once per install (stored in settings).
- [ ] Define the money type (integer minor units) and Rust/JS helpers; decide the currency scale (e.g. 100).

### 1.2 Convert tables to UUIDs, one at a time (tests green after each)
- [ ] `waiters` (pilot table: migration, model, service, commands, `api.js`, page)
- [ ] `categories`, `items`
- [ ] `raw_materials`, purchases, month-closing tables (and audit/guard triggers from migrations 010-013)
- [ ] `expenses`
- [ ] `sales`, `sale_items` (and the reversal logic)
- [ ] `users`, `settings` (single-row settings stays; add `restaurant_id`)
- [ ] Update every foreign-key reference, query and test fixture.

### 1.3 Integer money
- [ ] Convert price/cost/total columns to integer minor units (after UUIDs, to keep diffs reviewable).
- [ ] Update `financial_service`, `report_service`, `dashboard_service`, `month_closing_service`, `archive_*`, `export` and PDF code.
- [ ] Frontend: central formatting in `utils/currency.js`; remove ad-hoc float math in pages.
- [ ] Add rounding tests (tax-free sums, large carts, many small lines).

### 1.4 Soft deletes and sync metadata
- [ ] Replace hard deletes with `deleted_at`; filter in every query.
- [ ] Maintain `updated_at` on every write (service layer or triggers).

### 1.5 Outbox
- [ ] Call `sync::queue::enqueue` from every write path (insert/update/soft-delete), inside the same transaction as the write.
- [ ] Define the JSON payload format per table (the contract Phase 2 implements).
- [ ] Tests: each write produces exactly one outbox row; rolled-back writes produce none.

### 1.6 Session gate
- [ ] Store logged-in state in Tauri managed state after `login`; add a guard used by every command except activation and login.
- [ ] Take the sale's user id from the session, not the request.
- [ ] Add change-password (requires current password); raise the minimum length.
- [ ] Return errors instead of `unreachable!` for unknown sync operations.

### 1.7 Existing-data migration
- [ ] Migration path from the old schema to the new one with no data loss; verify with the sample DB (row counts, totals before/after must match exactly).
- [ ] Take an automatic pre-migration backup of `natra.db`.

### 1.8 Frontend
- [ ] Update `api.js` and all pages for UUID ids (string ids, no numeric assumptions, no `parseInt`).
- [ ] Update dashboards/reports for integer money.

**Done when (M1):** all tests green, sample DB migrates with identical totals, app works end to end locally.

## Phase 2 — PostgreSQL schema and sync functions (~1 week; SQL, run in the Raff console)

- [ ] Tables mirroring the local schema (UUID, `bigint` money, `timestamptz`, `restaurant_id`, soft deletes).
- [ ] `change_log` with a global monotonically increasing `seq`.
- [ ] Restricted role `natra_app`: no DDL, minimal privileges; separate role for the website licensing tables.
- [ ] `push_changes(batch)`: idempotent by UUID, applies rules, writes `change_log`.
- [ ] `pull_changes(since_seq, limit)`: returns changes after the cursor.
- [ ] `schema_version()` for the app compatibility check.
- [ ] Rules/triggers: closed month rejects late purchases; settlement applied once; reversal idempotent and window-checked; finalized financials locked; no hard deletes.
- [ ] `licenses` table (license id, machine code, revoked, expiry) for optional online checks.
- [ ] Tests against the scratch Postgres: duplicate pushes, out-of-order batches, rule violations, large batches.
- [ ] Verify with Raff: whether the managed read-write user can create/drop tables; Raff CA certificate; pooled vs direct endpoint behavior.

**Done when:** two simulated clients push/pull through the functions with correct merged results.

## Phase 3 — Sync client and Settings -> Sync (~2 weeks)

- [ ] Remove `libsql` and replace the Turso stub with a `tokio-postgres` + `rustls` client behind a `push`/`pull` trait.
- [ ] Connect -> one batched transaction -> disconnect; no prepared statements on the pooled port (fallback to direct).
- [ ] Push loop: drain outbox in batches, mark synced, retry with backoff, park failed rows.
- [ ] Pull loop: apply remote changes in a transaction without re-enqueueing them; store the cursor per device.
- [ ] Conflict handling per `OFFLINE_SYNC_PLAN.md` Section 7; surface rejections to the user.
- [ ] Initial sync for a joining device (full pull) and progress UI.
- [ ] `schema_version` check; refuse to sync if the app is too old.
- [ ] Credentials: password in the OS credential store (`keyring`), never returned to the frontend; remove the Turso token from `settings`.
- [ ] Commands: `save_sync_config`, `test_sync_connection`, `clear_sync_config`, `sync_config_status`.
- [ ] Settings -> Sync screen: host, port, database, user, password, SSL mode, CA certificate import, Test/Save/Clear; re-ask the account password for these actions.
- [ ] Setup-code export/import (passphrase-encrypted) for joining devices.
- [ ] Shared-account flows: New restaurant vs Join existing restaurant; change-password propagation.
- [ ] UI: online/offline indicator, last sync, pending/failed counts, "credentials rejected" message.
- [ ] Tests: offline for days then sync, interrupted sync, two devices editing the same record, clock skew, password change.

**Done when (M2):** two real devices make sales offline, sync, and show identical data and reports.

## Phase 4 — Licensing in the app (1-1.5 weeks; after the session gate exists)

- [ ] 4.1 Write the license format spec (`v`, `kid`, license id, machine code, customer, issued, optional expiry; signature over exact payload bytes) with cross-language **test vectors**.
- [ ] Embed one or more public keys by `kid` (supports rotation); the private key is never in the repo.
- [ ] Machine code (hashed hardware fingerprint, e.g. `machine-uid`) and display on the activation screen.
- [ ] License verification in Rust (signature, machine code, expiry, clock-rollback detection) and storage of the signed blob; re-verify on every launch and at several points.
- [ ] Activation gate: every command except `activation_status`, `activate`, `check_license_request` refuses to run without a valid license.
- [ ] Activation screen: machine code, Request key, Copy request, Paste key, Import key file, Check approval.
- [ ] "Request activation key": send request to the website API; store `request_id` + `status_token`; fallback to pasting them.
- [ ] "Check approval": call the status endpoint; verify the returned license locally; handle pending/approved/rejected/unknown/offline; optional auto-check while the screen is open; clear stored id/token after activation.
- [ ] Compiled-in website URL (not user-editable), HTTPS, timeouts, response size limit.
- [ ] License status page (status, expiry, license id); optional online revocation check during sync.
- [ ] Tests: valid, tampered, wrong machine, expired, clock rollback, locked when unlicensed, each approval-status response.

**Done when (M3):** a fresh install does nothing until a valid key for that machine is entered or fetched.

## Track W — Website (separate project, parallel)

- [ ] Choose stack/hosting; pick an Ed25519 library; run the cross-language test vectors.
- [ ] `licenses` and `license_requests` storage (restricted DB role; tokens stored hashed).
- [ ] `POST /api/license/requests` (validation, captcha, rate limits, per-machine/per-IP pending limits).
- [ ] `POST /api/license/status` (constant-time token check, rate limits, identical answers for unknown ids).
- [ ] Admin panel behind login + 2FA: list, search, approve (sign), reject with reason, revoke, renew; manual "paid" field.
- [ ] Signing isolated in one small endpoint; private key in the host's secret store (or a managed key service if it supports Ed25519); idempotent approval; daily issue cap; notification and audit log on every issue.
- [ ] Back up the signing key securely; document key rotation.
- [ ] Tests: approve twice returns the same key; rejected flow; rate limits; tampering.

## Phase 5 — Hardening, security fixes, packaging, pilot (1-2 weeks)

- [ ] Finish the `innerHTML` audit and strict CSP; escape or `textContent` everywhere.
- [ ] Long-offline and failure tests: weeks offline, huge outbox, app killed mid-sync, duplicate pushes, clock skew, Postgres unreachable, wrong credentials, schema mismatch.
- [ ] Retention: archive old sales and prune `change_log` once all devices pass a cursor; monitor the 2 GB.
- [ ] Extra backups: scheduled `pg_dump` off Raff (Raff keeps only 3 days); restore drill.
- [ ] Decide on `panic = "abort"` vs the poisoned-mutex recovery in release builds.
- [ ] Performance check with realistic data volume (a year of sales) on a low-end Windows PC.
- [ ] Installer build and signing, update path, CI release run (`cargo test` gate stays).
- [ ] Update README (real structure, setup, sync, licensing, backup/restore).
- [ ] Pilot in one restaurant with 2-3 devices for 1-2 weeks; collect issues; fix.

**Done when (M4):** pilot runs stably; backup restore tested; release installer built by CI.

## Main risks

| Risk | Mitigation |
|---|---|
| UUID/money conversion breaks calculations | One table at a time; sample-DB totals must match exactly; keep tests green |
| Sync corrupts shared data | Rules inside Postgres functions; idempotent pushes; scratch-DB tests first |
| Signing key leak or loss | Secret store, offline backup, `kid` rotation, issue caps and alerts |
| Shared account = no access control or audit | Documented trade-off; optional owner PIN; revisit multi-user later |
| Free-tier limits (1 GB RAM, 2 GB disk, 3-day backups) | Retention job, small batches, external `pg_dump` |
| Offline device outlives a revoked key or changed password | Documented; optional "sync at least every N days" rule |
