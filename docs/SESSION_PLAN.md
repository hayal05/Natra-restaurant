# NATRA — Work Sessions (sized for Claude free-plan limits)

Regroups the 263 tasks of `TASK_BREAKDOWN.md` into **27 sessions of about 10 tasks each**. One session = one chat / one usage-limit window.

Honest note: nobody can promise exactly 10 tasks per limit. The free-plan allowance depends on how much text is read, written and attached, so sessions are built to be cheap:
- tasks within a session touch the **same few files**, so little needs to be read;
- Claude is told to **open only the listed files**, not the whole project;
- every task is a small commit; if the limit hits early, stop at the last finished task and carry the rest to the next session.

## Rules that keep sessions cheap

00. **MAIN RULE: just build it, do not try to compile.** The owner compiles and tests on his own PC after the build is complete. Claude never installs or runs Rust in chat and never treats "not compiled" as a blocker. See `docs/MAIN_RULES.md`.

0. **No GitHub until finished (owner decision).** The zip with its `.git` is the only repository; no CI runs, so `scripts/check.ps1` on your PC is the gate; P0-05 (push + CI) moves to the end. Details: `docs/GIT_WORKFLOW.md`.

1. **Upload the latest zip** each time (from the previous session's output) and say "open only the files listed for this session".
2. Start every chat with the **start prompt** below plus the contents of `docs/PROGRESS.md` (keep it under ~40 lines).
3. Ask for **changed files only** (or a short patch), not full-file rewrites of big files such as `month_closing_service.rs` (19 KB), `sales_service.rs` (16 KB), `report_service.rs` (14 KB).
4. Keep replies short: "list tasks done, tests status, next task" and nothing more.
5. Don't paste whole logs; paste only the **last ~30 lines of a failing `cargo test`**.
6. Deliver the zip **after every task** (see Delivery protocol), so the last finished task is never lost.
7. Never paste passwords, connection strings or the signing key into any chat.

### Delivery protocol (applies to every task, every session)

Claude cannot see how much of the usage limit is left, so it cannot know when a limit is "about to finish". The safeguard is to make sure **nothing is ever undelivered**:

1. Finish one task (code + its Verify step as far as the sandbox allows).
2. Tick its box in `TASK_BREAKDOWN.md` and update `docs/PROGRESS.md` ("Last completed: <task id>", blocked items, next task).
3. **Re-zip the whole project to `/mnt/user-data/outputs/Natra-restaurant-main.zip` and deliver it (present_files) immediately** — after every task, not at the end of the session.
4. Say in one line what was done and what comes next, then **continue automatically to the next task** in the session without asking, unless blocked or a decision from the owner is needed.
5. If a task cannot be completed (failing test that can't be fixed quickly, missing information), record it under "Blocked" in `PROGRESS.md`, deliver the zip as it stands (never ship a half-edited, non-compiling state: revert the unfinished edit first), and move to the next independent task.
6. If the limit hits, the last delivered zip is the current state and `PROGRESS.md` says exactly which task is next. Upload that zip in the next chat.

Each delivered zip therefore always contains: working code up to the last completed task, ticked checklists, and an accurate `PROGRESS.md`.

### Start prompt (copy into each new chat)
> Project: NATRA (Tauri/Rust + vanilla JS). Plan: docs/OFFLINE_SYNC_PLAN.md. I am on **Session SXX** of docs/SESSION_PLAN.md. Do only these tasks, in order, one small commit each: [paste the task IDs]. Open only these files: [paste the file list]. Follow the Delivery protocol in docs/SESSION_PLAN.md: after EACH task tick the box, update docs/PROGRESS.md, re-zip and deliver the zip, then continue to the next task automatically without asking. Keep replies to one or two lines per task. PROGRESS.md: [paste]

### About running tests
**Main rule: do not try to compile in chat (see `docs/MAIN_RULES.md`).** The sandbox I use in chat has no Rust toolchain anyway, so `cargo test` is not run there. In Session 01 I try to install one from Ubuntu packages; if that works I run the tests in chat. If not, you run `cargo test` on your PC and paste only the failing tail; manual UI checks are always yours.

---

## Sessions

Legend: IDs refer to `TASK_BREAKDOWN.md`. "Open" lists the only files that should be read.

| Session | Tasks | Open only |
|---|---|---|
| **S01** Repo hygiene + baseline | P0-01–P0-08, P0-14, P0-15 | `package.json`, `.github/workflows/*.yml`, `Cargo.toml`, `README.md`, all `src/js/**` (grep only) |
| **S02** Sample DB + local Postgres + helpers | P0-09–P0-13, P0-16, P1-01–P1-04 | `migrations/*.sql` (headers only), `database/migrations.rs`, `Cargo.toml`, `models/settings.rs` |
| **S03** Foundations + waiters (start) | P1-05–P1-14 | `database/migrations.rs`, `models/waiter.rs`, `services/waiter_service.rs`, `commands/waiters.rs`, `api.js`, `pages/waiters.js`, `001_initial.sql` |
| **S04** Waiters tests + categories + items (start) | P1-15–P1-24 | waiter tests, `services/inventory_service.rs`, `models/item.rs`, `models/category.rs`, `commands/items.rs` |
| **S05** Items UI + raw materials + purchases | P1-25–P1-34 | `pages/items.js`, `product-card.js`, `pos.js` (item parts), `raw_material_service.rs`, `commands/raw_materials.rs`, `003_raw_materials.sql`, `012_*.sql` |
| **S06** Month closing + expenses + sales (start) | P1-35–P1-44 | `month_closing_service.rs`, `commands/month_closing.rs`, `expense` files, `sales_service.rs`, `002_sales.sql` |
| **S07** Sales UI + users/settings + checkpoint | P1-45–P1-54 | `waiter_service.rs`, `pos.js`, `waiter-receipt.js`, `auth_service.rs`, `settings_service.rs`, `backup/*` |
| **S08** Integer money: schema + services | P1-55–P1-64 | `financial_service.rs`, `report_service.rs`, `dashboard_service.rs`, `month_closing_service.rs` (money parts), `backup/export.rs`, `archive_*.rs` |
| **S09** Integer money UI + soft deletes (start) | P1-65–P1-74 | `utils/currency.js`, pages (money parts), `charts`, all services (grep `DELETE`) |
| **S10** Soft deletes finish + outbox | P1-75–P1-84 | `sync/queue.rs`, `005_sync.sql`, services (write paths), `docs/SYNC_PAYLOADS.md` |
| **S11** Session gate | P1-85–P1-94 | `lib.rs`, all `commands/*.rs` (signatures), `auth_service.rs`, `pos.js`, settings page, `sync/queue.rs` |
| **S12** Upgrade tests + Postgres schema (start) | P1-95, P2-01–P2-09 | migration tests, `docs/SYNC_PAYLOADS.md` |
| **S13** Postgres roles + push/pull | P2-10–P2-19 | `postgres/*.sql`, `docs/SYNC_PAYLOADS.md` |
| **S14** Postgres rules + license tables + tests | P2-20–P2-29 | `postgres/*.sql`, migrations 010–013 (rule reference) |
| **S15** Raff setup + sync client start | P2-30–P2-32, P3-01–P3-07 | `Cargo.toml`, `sync/*`, `commands/settings.rs`, `services/settings_service.rs` |
| **S16** Credentials + push + pull start | P3-08–P3-17 | `sync/*`, `commands/settings.rs` |
| **S17** Pull + loop | P3-18–P3-27 | `sync/*`, `lib.rs`, `pages/settings.js` |
| **S18** Join device + Sync UI | P3-28–P3-37 | `pages/settings.js`, `auth/initialization.js`, `auth/login.js`, `header.js`, `commands/auth.rs` |
| **S19** Sync tests + licensing core | P3-38–P3-42, P4-01–P4-05 | `sync/*` tests, new `license/` module |
| **S20** Machine code + verification + gate | P4-06–P4-15 | `license/*`, `lib.rs`, `commands/mod.rs` |
| **S21** Activation screen + request/approval | P4-16–P4-25 | `index.html`, `app.js`, `router.js`, `auth/*`, `license/*` |
| **S22** Approval finish + license page + XSS fixes | P4-26–P4-33, P5-01, P5-02 | `license/*`, `pages/settings.js`, `docs/INNERHTML_AUDIT.md`, listed JS files |
| **S23** Website: setup + public endpoints + admin start | W-01–W-10 | website repo only (separate chat), `tests/license_vectors.json` |
| **S24** Website: admin + approval + signing | W-11–W-20 | website repo |
| **S25** Website finish + app hardening | W-21–W-24, P5-03–P5-08 | website repo, `tauri.conf.json`, `sync/*` |
| **S26** Retention, backups, release | P5-09–P5-18 | `backup/*`, `sync/*`, `.github/workflows/*`, `README.md` |
| **S27** Pilot and fixes | P5-19–P5-21 | issue log, files named by each issue |

Totals: 27 sessions; 26 with 10 tasks, the last with 3 (kept as a buffer for fixes).

## If a session is heavier than expected

- Sessions containing several **M** tasks (S06, S08, S11, S14, S17) are the likeliest to run out early. Stop at the last green task; the remaining IDs become the first tasks of the next session. Tick only what passed.
- If one task keeps failing, don't burn the limit on it: note it in `PROGRESS.md` under "Blocked", skip to the next independent task.
- Tasks are ordered so that each one leaves the app **compiling and tests green** (that is why UUID conversion is table by table); never stop in the middle of a table without noting it in `PROGRESS.md`.

## Who does what

- **Claude (in chat):** writes the code and SQL, updates docs, produces the updated zip, runs what the sandbox supports (Node/npm tasks, text and SQL checks; Rust if S01 manages to install it).
- **You:** run `cargo test` / the app on your Windows PC when the sandbox can't, run the manual checks, use the Raff console (S12, S15), keep the signing key and credentials private, deploy the website.
