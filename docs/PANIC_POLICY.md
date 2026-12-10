# Panic policy for release builds (P5-15) — DECISION RECORDED

**Decision: the release build UNWINDS on a panic (`panic = "unwind"`); it no longer aborts. Background loops are
supervised and restarted. Decided in the chat on 2026-12-10 from the code as it stands; the owner may overrule it.**

## The question
`Cargo.toml` had `[profile.release] panic = "abort"`, while the code was written for recovery: `Db::lock` takes a poisoned
mutex back (`database/connection.rs`), the session treats a poisoned lock as logged out (`session.rs`), the license cache
fails closed (`license/state.rs`), and the sync helpers use `unwrap_or_else(|e| e.into_inner())`. With abort a panic never
unwinds, no mutex is ever poisoned and all of that code is dead in the shipped app. The two settings contradicted each other.

## Options
| | `abort` | `unwind` (chosen) |
|---|---|---|
| A bug in a background job (sync, backup, archive) | the whole app closes, possibly while a waiter is taking an order | the job stops; the app stays open; with supervision the job restarts |
| A bug in one command | app closes | that request fails; the app stays open |
| Data safety | safe: SQLite rolls back an unfinished transaction on the next start | safe: the transaction guard is dropped during the unwind and rolls back at once |
| Poison recovery code | unreachable | reachable (and tested) |
| Binary size / speed | a little smaller / faster | a little larger (unwind tables); no measurable effect on a restaurant app |
| Failure is visible | loudly (window vanishes) | quietly, so it MUST be logged and supervised |

For a point-of-sale system the app staying open during service matters more than a few kilobytes, and data is safe both ways.
Unwinding is only acceptable if a panic cannot silently switch a feature off, which is why the next part exists.

## What was changed
1. `src-tauri/Cargo.toml`: `[profile.release] panic = "unwind"` (with a comment pointing here).
2. NEW `src-tauri/src/supervise.rs`: `spawn_supervised(name, make)` runs a loop as its own task; if it panics it logs
   `[supervisor] background task ... panicked; restart N in S s` and starts a fresh copy after 5, 10, 20 ... at most 300 seconds.
   A loop that returns normally, or is cancelled at shutdown, is not restarted. The sync loop, the daily backup loop and the
   daily archive loop (`sync/manager.rs`, `backup/manager.rs`, `backup/archive_manager.rs`) now start through it. Their state
   (retry counters, schedules) starts fresh after a restart, which is harmless.
3. `supervise::install_panic_hook()` (called first in `lib.rs::run`): one log line `[panic] at file:line`. The panic MESSAGE is
   left out on purpose: `unwrap()` on an error prints the value, and logs must never hold private data (P5-04).
4. Tests in `supervise.rs` (3): delays grow 5-10-20-40-80-160-300 and stay capped; a loop that panics twice is restarted
   twice and then runs; a loop that ends normally is never restarted. `scripts/check_panic_policy.mjs` (in `check.ps1`; run in chat:
   ok) fails if the profile goes back to abort, if one of the three loops is started without the supervisor, or if the hook
   starts printing the message.

## What this does NOT do
- It does not catch panics inside a Tauri command and turn them into friendly errors; the request fails and the window shows
  the generic failure. Hunting `unwrap()`/`expect()` in command paths (about 2,000 sites, mostly tests and constants) is a
  separate clean-up if the pilot (P5-19) shows a real crash.
- A panic while the database mutex is held is recovered by `Db::lock` (the connection is still good, a rolled-back transaction
  leaves no partial data). Sync/backup helper locks recover the same way.

## Manual check (yours)
Not needed for the policy itself. If you want to see it work: build a debug copy, add a temporary `panic!()` at the top of one
loop iteration, start the app and watch the console: the `[panic]` line, then `[supervisor] ... restart 1 in 5 s`, and the app
stays open. Remove the panic afterwards.
