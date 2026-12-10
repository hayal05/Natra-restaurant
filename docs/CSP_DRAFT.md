# Content Security Policy — DRAFT (P0-16)

**ENABLED in P5-03** (`src-tauri/tauri.conf.json` -> `app.security.csp`). Differences from the draft below: `asset: http://asset.localhost` removed from `img-src` (the asset protocol is not used). Guarded by `scripts/check_csp.mjs` (in `check.ps1`).

P5-03 change needed by the CSP: the waiter receipt iframe (`srcdoc`) inherits the policy, so its inline `<style>` would have been blocked; the styles now live in `src/css/waiter-receipt.css`, linked from the receipt HTML.

If a page misbehaves on your PC: open the webview console (right-click > Inspect), look for "Refused to ...", and loosen only the directive it names.

## Strict string (target)

```
default-src 'self'; script-src 'self'; style-src 'self'; style-src-attr 'unsafe-inline'; img-src 'self' data: asset: http://asset.localhost; font-src 'self'; connect-src 'self' ipc: http://ipc.localhost; object-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'
```

Same string, as it would sit in `tauri.conf.json` (`app.security.csp`):

```json
"security": { "csp": "default-src 'self'; script-src 'self'; style-src 'self'; style-src-attr 'unsafe-inline'; img-src 'self' data: asset: http://asset.localhost; font-src 'self'; connect-src 'self' ipc: http://ipc.localhost; object-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'" }
```

## Why each part

| Directive | Reason (from a scan of `src/`) |
|---|---|
| `default-src 'self'` | Everything loads from the bundled `src/` folder; no CDN, no web fonts, no `@import`/`url()` in CSS. |
| `script-src 'self'` | Only `<script type="module" src="js/app.js">` exists. No inline `<script>`, no `onclick=` attributes (handlers are set as properties, e.g. `cancel.onclick = ...`, which CSP allows). No `eval`. |
| `style-src 'self'` | All CSS is in `src/css/*.css` linked files. |
| `style-src-attr 'unsafe-inline'` | **Needed for now:** 49 `style="..."` attributes inside JS templates, plus ~26 `.style.` / `setAttribute("style")` uses. Removing this later means moving them to CSS classes (optional hardening). Note: `.style.x = ...` from JS is allowed by CSP; only `style="..."` markup needs this. |
| `img-src ... data:` | Waiter profile photos are stored/displayed as data URLs (`waiters.js`). Confirm in P5-03; if photos move to files, `data:` can go. |
| `img-src asset: http://asset.localhost` | Only if the Tauri asset protocol is used; harmless otherwise. Remove if unused after testing. |
| `connect-src ipc: http://ipc.localhost` | Tauri v2 `invoke()` goes through `ipc:` (Windows: `http://ipc.localhost`). The frontend makes **no** `fetch()`/XHR calls. Sync to Postgres is done by Rust, not the webview, so no remote hosts are needed here. |
| `object-src 'none'`, `base-uri 'none'`, `form-action 'none'`, `frame-ancestors 'none'` | No plugins, `<base>`, form posts or framing are used. |

## Rollout plan (for P5-03)
1. Fix the 15 REVIEW rows in `docs/INNERHTML_AUDIT.md` first (CSP does not stop injected HTML, only injected script).
2. Set the string in `tauri.conf.json`, run the app (`npm run dev`), open the webview console, and visit every page (login, POS, items, waiters, raw materials, expenses, reports, month closing, archives, settings). Any "Refused to ..." message names the directive to adjust.
3. Check: waiter photo shows, charts render, receipts/PDF export work, backup/restore buttons work.
4. If something breaks, loosen only that directive, not `default-src`.
