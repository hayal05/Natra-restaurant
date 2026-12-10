# DECISIONS (open items from OFFLINE_SYNC_PLAN.md)

Statuses: **pending** = owner has not decided yet. Update the status and date when decided.

| # | Decision | Options | Why it matters | Needed by | Status |
|---|---|---|---|---|---|
| D1 | Key expiry policy | **DECIDED 2026-12-10: the admin sets a custom expiry date per key at approval (blank = perpetual).** | The payload carries `expires` only when the admin sets it; renewal = a new key with a later date | S19 | **decided** |
| D2 | Owner PIN | Yes (single PIN gating reports/profit, settings, reversals, month closing) or No | Optional add-on, not included unless requested; adds a PIN screen and command guards (plan §security, "Optional low-cost add-on") | S11 (session gate) | **pending** |
| D3 | Preferred contact channel shown to customers | e.g. phone, WhatsApp, Telegram, email | Shown on the activation screen and license request page | S21 (activation screen) | **pending** |
| D4 | Website stack and hosting | **DECIDED 2026-12-10: keep the deployed Flask + Neon + Render site (Natra-tech); plan in `docs/WEBSITE_INTEGRATION.md`** | Decides the signing library and where the signing key/secrets live (plan §licensing website, "Open items") | S23 (website setup) | **decided** |
| D5 | Which installer to give restaurants | NSIS `-setup.exe` only, or MSI only (today `tauri.conf.json` builds both) | MSI and NSIS are separate Windows installs: putting one over the other leaves two program entries (data is shared). Recommendation: ship NSIS only and set `bundle.targets` to `["nsis"]` | P5-17 | **pending** |
| D6 | Payment proof | **DECIDED 2026-12-10: the customer uploads a payment screenshot WHILE requesting (mandatory at submit).** The main path is the website request form; the app's online request (no screenshot possible) leaves the request `awaiting_proof` until the proof is added with the request id + token. Approval is blocked until a proof exists and the admin has ticked "paid". | The app's JSON request is capped at 16 KB and has no file field | W-03, W-13, W-30 | **decided** |
| D7 | Online revocation now or later | Mirror each license to the restaurant cloud database (W-31) now, or only key expiry for now | Adds a second database connection (Raff, TLS + CA) to the website; without it a license can only end by expiry | W-19, W-31 | **pending** |
| D8 | Signing key | **DECIDED 2026-12-10: reuse the existing `NATRA_LICENSE_PRIVATE_KEY` IF it was never exposed** (never in a chat, screenshot, log, repo or zip; only in the Render secret). If any doubt, generate a new one instead. | The public key is derived from the existing seed on the owner's machine and pasted into the app (`license/keys.rs`); the private seed never leaves Render | W-20, W-22 | **decided (conditional)** |

## Related open item (not one of the four above)
- Payment provider, and whether license approval is manual or webhook-based — **pending**. Needed by S23.

## Already decided (from `PROGRESS.md`)
Offline-first SQLite + Raff PostgreSQL direct connection; shared restaurant account; per-device license keys approved via website; "Check approval" button; UUID + integer money; modify in place.
