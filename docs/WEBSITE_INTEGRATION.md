# WEBSITE INTEGRATION PLAN (track W, adapted to the existing site)

The licensing website is a SEPARATE project, already deployed: **Natra-tech** (Flask 3, Neon PostgreSQL, gunicorn on Render,
Python 3.12, `psycopg2`, `cryptography`). It was reviewed on 2026-12-10 (zip `Natra-tech-main`). It already has a manual-payment
license workflow (`app/licensing.py`, `app/routes/licenses.py`, admin screens under `/admin/licenses`), but it speaks a
different protocol from this app. This file is the contract and the work list. Task ids W-01..W-34 are in `TASK_BREAKDOWN.md`.
Decision D4 (stack and hosting) is therefore **decided: keep Flask + Neon + Render.**

## 1. What does not match today
| Area | Website now | App expects (source of truth) |
|---|---|---|
| Key | `NATRA1.<b64 json>.<sig>`, signed over the base64 TEXT | `<b64url payload>.<b64url sig>`, signed over the exact payload BYTES (`docs/LICENSE_FORMAT.md`) |
| Payload | `v, product, hardware, request, issued` (date) | `v:1, kid, id` (UUID), `machine, customer, issued` (UTC `...Z`), optional `expires` |
| Machine id | free text 8-180 chars | `XXXX-XXXX-XXXX-XXXX`, alphabet `23456789ABCDEFGHJKLMNPQRSTUVWXYZ`, normalized (`license/machine.rs`) |
| API | HTML form, screenshot mandatory | JSON `POST /api/license/requests` and `/api/license/status` (`license/website.rs`) |
| CSRF | every POST needs a token | the app sends none: `/api/license/*` must be exempt |
| Rate limits | in memory per gunicorn worker (lost on restart) | needs limits that survive restarts and workers |
| Revocation | none | row in `licensing.licenses` on the restaurant's cloud database (`postgres/024`, read by `license_status()`, `postgres/025`) |
Good already: the status token is stored only as a SHA-256 hash; the private key is read from the `NATRA_LICENSE_PRIVATE_KEY` Render secret.

## 2. The contract
**`POST /api/license/requests`** body `{machine_code, restaurant, contact}` (JSON, at most 16 KB).
- Validate `machine_code` with the app's exact rule (4 groups of 4, alphabet above, canonical uppercase); `restaurant` 1-100 and `contact` 1-200 characters, no control characters.
- Answer `201 {request_id, status_token}`. Both are printable ASCII without spaces, 8-256 characters (the app refuses anything else). Use a random public id (not the sequential row id) and `secrets.token_urlsafe(32)` (43 characters) for the token; store only the token hash.
- Errors: 4xx `{"error": "<sentence the person can read>"}`; 429 when limited; 5xx otherwise.

**`POST /api/license/status`** body `{request_id, status_token, machine_code}`.
- `200 {status: "pending"}`; `200 {status: "approved", license: "<key>"}`; `200 {status: "rejected", reason: "<text>"}` (the app shows the reason, cut to 200 characters).
- Unknown id, wrong token, or a machine code that differs from the stored one: the SAME `404 {"error": "not found"}` (the app treats every other 4xx as "unknown", so nothing is learned). Constant-time token compare. 429 when limited.

**Transport rules the app enforces:** HTTPS only; redirects are NOT followed (the configured base URL must be the final host, no http->https or www hop); replies under 64 KB; connect + total timeouts; `User-Agent: NATRA/<version>`.

**Key (`docs/LICENSE_FORMAT.md`):** payload bytes = UTF-8 JSON `{"v":1,"kid":"k1","id":"<lowercase uuid>","machine":"<canonical code>","customer":"<1-200 chars>","issued":"<YYYY-MM-DDTHH:MM:SSZ>","expires":"<same format, optional, never null>"}`; signature = strict Ed25519 over those exact bytes; key = `b64url(payload) + "." + b64url(signature)`, no padding. The website runs the same steps 1-5 on its own output before it stores or returns a key, and the shared vectors `tests/license_vectors.json` run in the website's tests.

## 3. Design decisions made in this plan
1. **Keep the request workflow in Neon**, where the admin screens and proof images already are. The cloud (Raff) copy is a mirror for revocation only (W-31, optional).
2. **Proof of payment is uploaded while requesting (decision D6).** The website request form requires the screenshot at submit and shows the request id and status token; the person pastes both into the app (existing "I already have a request" path, P4-23), or the app finds nothing to link and the key is pasted by hand. The app's own "Send request online" cannot send a file (JSON, 16 KB cap), so such a request is created `awaiting_proof` and the status page / an "Add proof" form (request id + token) completes it. Approval needs a proof AND the admin's "paid" tick (checked outside the app); an override needs a note.
2b. **Expiry is chosen by the admin per key (decision D1).** The approve form has an optional expiry date (end of that day, UTC); blank = perpetual. `expires` is left out of the payload when blank (never `null`).
3. **No captcha on the JSON API** (the app cannot solve one); use per-IP, per-request-id and per-machine limits stored in the database. Captcha stays on the web form.
4. **Old `NATRA1` keys are legacy**: they will not verify in the app. Mark old rows `legacy`, keep them readable, re-issue on request.
5. **Signing key (D8, decided):** reuse the existing `NATRA_LICENSE_PRIVATE_KEY` if the owner confirms it was never exposed; if there is any doubt, generate a new one on a trusted machine. Either way the public key reaches the app through `--public-from-env` / W-26. The private seed is never pasted in a chat or committed; only the public key travels to the app.

## 4. Work list (website repo unless it says APP)
Phases map to the tasks in `TASK_BREAKDOWN.md` track W.
| Phase | Tasks | Size | Result |
|---|---|---|---|
| 0 Decisions | D1 and D6 decided; D7 (revocation) pending; D8 decided (reuse the existing key if never exposed) (`DECISIONS.md`) | owner | schema and admin screens can be fixed |
| 1 Crypto core | W-02, W-25, W-26 | S | `app/license_v1.py`: machine-code rule, `sign_key`, Python verifier (steps 1-5), vector tests, sign-then-verify test |
| 2 Schema | W-03, W-27 | S | idempotent `schema.sql` additions: public id, source, restaurant, contact, paid, nullable proof, `licenses`, `license_audit`, rate-limit table, legacy flag |
| 3 JSON API | W-04..W-09, W-28 | M | `api_licenses` blueprint, CSRF exempt for `/api/license/*` only, uniform 404, DB-backed limits, body size cap |
| 4 Admin | W-10..W-19 (adapted), W-29 | M | approve builds + signs + self-verifies + stores; idempotent; expiry choice; paid gate; reject reason; audit; daily cap |
| 5 Public pages | W-30 | S | web form takes the canonical machine code; status page shows the wrapped key; old path retired |
| 6 Revocation mirror (optional) | W-31 | M | on approve/revoke also write `licensing.licenses` on the Raff database as `natra_licensing` over TLS (CA), retry-safe `INSERT ... ON CONFLICT` |
| 7 Hardening | W-32 | S | headers/size limits on the JSON routes, real-database smoke test on Neon (so far only a stub was used) |
| 8 Connect | W-20..W-24, W-33, W-34 | S-M | production key, APP: `WEBSITE_BASE_URL` + `("k1", [..32 bytes..])`, end-to-end test, refusal tests |
Size estimate: about 600-900 new or changed lines of Python and templates plus tests, without phase 6. A useful first milestone is phases 1-3: the app's "Send request online" and "Check approval" then work against the site while approval is still done on the existing admin page.

## 5. Order and risks
- Phases 1-3 only ADD things; the live site keeps working. Do not change `sign_license` in place until the new endpoints and tests exist.
- The app cannot go to customers before the production public key is in `license/keys.rs` (`TRUSTED_KEYS` is empty today).
- If two copies of a key exist (reissue, renewal), the app accepts any valid one for its machine; revocation is by license id (phase 6) or by expiry.
- Test the website with the Flask test client and the app's vectors; the end-to-end check needs the real app build (owner) and the deployed site.
