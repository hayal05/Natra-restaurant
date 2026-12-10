# BASELINE

Status: **incomplete — needs a PC with Rust** (the chat sandbox has no Rust toolchain and no network).

## cargo test (P0-06)
- Actual result: NOT RUN YET. Run `cd src-tauri && cargo test` and write the count here.
- Expected: 84 passing.
- Static cross-check only (not a test result): 86 `#[test]` attributes found in `src-tauri/src` (some may be `#[ignore]`d or conditional).

## cargo clippy (P0-08)
- NOT RUN YET. Run `cd src-tauri && cargo clippy --all-targets` and list the warnings here (do not fix yet).

## Sample DB (P0-11)
- Built by `python3 scripts/make_sample_db.py sample/sample.db` (deterministic, old 001-016 schema): 5 waiters, 3 categories, 20 items, 200 sales / 504 lines (6 reversed), 4 raw materials, 16 purchases, 16 expenses, 2 closed months. `sample/sample.db` is git-ignored (regenerate any time); `sample/sample_fingerprint.json` is committed.
- Fingerprint: `python3 scripts/fingerprint.py DB --out f.json`; compare: `python3 scripts/fingerprint.py DB --compare sample/sample_fingerprint.json [--scale 100]` (exit 0 = identical + PRAGMA foreign_key_check / integrity_check clean). Works before and after the UUID migrations (skips soft-deleted rows); use `--scale 100` once money is integer minor units (P1-54+).
- P1-51/52 on your PC: copy `sample/sample.db` to a temp folder, point the app at the COPY (or run the migrations on it via the app start), then run the compare command on the migrated copy. Expected: `fingerprint: IDENTICAL`, both PRAGMA checks clean.

- Sandbox (Linux, Rust 1.91) after P1-52: `cargo test` 239 passed, 0 failed, 1 ignored (`migrate_external_db`, the P1-51 runner). Windows run still to be recorded.
- P1-51/52 DONE in the sandbox: `NATRA_MIGRATE_DB=<copy.db> cargo test migrate_external_db -- --ignored --nocapture` runs the real startup path (pre-migration backup + migrations 017-026) on a COPY; then `python3 scripts/fingerprint.py <copy.db> --compare sample/sample_fingerprint.json` -> `fingerprint: IDENTICAL`, `foreign_key_check` clean, `integrity_check` ok. Same two commands work on a copy of your real database (the fingerprint compare is only meaningful for the sample).
