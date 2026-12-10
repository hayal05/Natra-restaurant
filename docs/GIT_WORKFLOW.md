# Git workflow while the project stays off GitHub

Decision (owner): **nothing is pushed to GitHub until the project is finished.**

Consequences and rules:
1. **The zip is the repository.** Every delivered zip contains `.git` with all commits (`baseline-v0.1.0` tag, branch `offline-sync`). Always upload/keep the *latest* zip and never edit an older one.
2. **No CI until the end.** GitHub Actions will not run, so `scripts/check.ps1` is the gate. Run it on your PC after each batch of tasks (`.\scripts\check.ps1`; add `-Build` at the end of each phase). Paste only the last ~30 lines of `check-output.txt` when something fails.
3. **P0-05 (push + green CI) is moved to the very end** (before the pilot, S26/S27). The workflows were already prepared (`npm ci`, Node 22, cache), so the first CI run is the first time the cloud Windows build is exercised; `-Build` locally reduces that risk.
4. **Back up outside Git too.** Keep each delivered zip (date it); it is your only copy of the history. Also copy it to a second place (USB / cloud drive).
5. **When you finally push:** the zip's history starts from a fresh "Baseline" commit, not from your existing GitHub history (if you have one). Two ways:
   - Existing GitHub repo with history: `git remote add origin <url>`, `git fetch origin`, then replay our commits on top of your real main: `git rebase --onto origin/main baseline-v0.1.0 offline-sync` (the baseline content equals your main, so this applies cleanly), push `offline-sync`, open a pull request.
   - New/empty repo: `git remote add origin <url>`, `git push -u origin main offline-sync --tags`.
6. Never commit `*.db`, `*.key`, `*.pem`, `backups/` (already in `.gitignore`), and never put credentials in the repo or the zip.
