# MAIN RULES (read first, every chat)

## Rule 1 — Just build it. Do not try to compile.
Owner decision: **build the code; do NOT try to compile or run it in the chat.**
The owner compiles and tests (`.\scripts\check.ps1` / `cargo test`) on his own PC after the build is complete.

What this means for Claude:
- Do not look for, install or run a Rust toolchain (`cargo`, `rustc`) in the sandbox, and do not spend time trying to make one work.
- Write the code and its tests carefully, then move on to the next task. Mark finished tasks `[~]` (written, not compiled) in `TASK_BREAKDOWN.md`; the owner changes them to `[x]` after his own run is green.
- Cheap checks that need no compiler are still fine and encouraged (e.g. replaying migration SQL in Python sqlite3, `node --check` on JS files, grep audits). They are not required to finish a task.
- Do not stop a session, ask questions, or wait because "it has not been compiled". Never report an uncompiled task as a blocker.
- When the owner later pastes failures (last ~30 lines of `cargo test`), fix them then; that is a separate task.

## Rule 2 — Delivery
Re-zip the whole project and deliver it after EVERY task, then continue to the next task automatically (see `SESSION_PLAN.md`, Delivery protocol).

## Rule 3 — No GitHub until finished
The zip is the only repository. Details: `docs/GIT_WORKFLOW.md`.
