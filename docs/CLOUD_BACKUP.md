# Cloud backup: scheduled `pg_dump` to a second location (P5-12)

Raff keeps only 3 days of nightly backups. This adds our own daily dump, stored in **two places you control**.
The desktop app cannot run `pg_dump` (and must not: the app role reads no table), so this is a script for the
owner's Windows PC. Nothing here changes the app or the schema version.

What you get each run: `natra-YYYYMMDD-HHMMSSZ.dump` (PostgreSQL custom format) plus `natra-....dump.json`
(size, SHA-256, server version, row counts before and after the dump) in the **Primary** folder, and an identical,
checksum-verified copy in the **Second** folder. Old dumps are removed after 30 days, always keeping the newest 7.

## One-time setup (about 15 minutes)

1. **Create the read-only role** (as the database owner, in a terminal with `psql`; the password goes on the command
   line only, never into a file):
   `psql -v ON_ERROR_STOP=1 -v backup_password='<long random one>' -f postgres/ops/backup_role.sql`
   Optional check: `psql -v ON_ERROR_STOP=1 -f postgres/ops/backup_role_test.sql`.
   `natra_backup` can only read. It cannot write, create or call any NATRA function. **Re-run the file after any
   migration that adds a table.**
2. **Install the PostgreSQL client tools** (just "Command Line Tools" in the Windows installer) of the **same major
   version as the server, or newer**. The script refuses an older `pg_dump`.
3. **Store the password in the PostgreSQL password file**, not in the script: create
   `%APPDATA%\postgresql\pgpass.conf` with one line `host:port:database:natra_backup:THE_PASSWORD`
   (a `\` or `:` inside the password is written `\\` or `\:`). Only your Windows user should be able to read that file.
4. **Pick the two locations.** Primary: default `%USERPROFILE%\NatraCloudBackups`. Second: must be somewhere else,
   such as another physical drive, a USB disk, a network share, or a cloud-synced folder (OneDrive, Google Drive).
   The two must not share one disk.
5. **Test with no dump made:**
   `.\scripts\backup_cloud.ps1 -DbHost <host> -Database <db> -CaFile <raff-ca.pem> -Second <second folder> -Check`
   It checks the tools, the TLS connection (always `verify-full`), read access to every table and that both
   folders are writable.
6. **First real run:** the same command without `-Check`. Verify: the `.dump` and `.dump.json` files exist in both
   folders and the last line of `backup-log.txt` says `Backup finished`.
7. **Schedule it (daily 02:30):** the same command with `-Register` (add `-At 03:15` to change the time). It creates
   the Windows task "Natra cloud backup" for **your** user (that is where the password file is). A PC that was off at
   that time runs it when it is next on. Try it now: `Start-ScheduledTask -TaskName "Natra cloud backup"`.

The connection details can also come from variables instead of parameters: `NATRA_PG_HOST`, `NATRA_PG_PORT`,
`NATRA_PG_DB`, `NATRA_PG_USER`, `NATRA_PG_CA`, `NATRA_PG_BIN`, `NATRA_BACKUP_PRIMARY`, `NATRA_BACKUP_SECOND`.
None of them is a secret.

## What the script checks, and what the exit codes mean

| Exit | Meaning |
|---|---|
| 0 | Dump verified (readable by `pg_restore --list`, every table present) and the second copy has the same SHA-256 |
| 1 | Setup problem: missing option, tools, CA file, password source, folder, cannot connect, `pg_dump` older than the server |
| 2 | Dump or verification failed (nothing is kept under a real name; only a finished, verified file is renamed from `.partial`) |
| 3 | First copy is good, second location failed: **the backup is not redundant, fix it today** |

Every run appends to `backup-log.txt` in the Primary folder. Look at it (or at the newest file's date) once a week;
a silent scheduler is the usual way backups die.

## Safety notes

- A dump contains **everything**: sales, user password hashes and the licensing tables. Keep both folders on drives
  you trust (BitLocker or an encrypted cloud account). Never e-mail a dump or put it in the project zip
  (`*.dump` and the backup folders are in `.gitignore`).
- TLS is never switched off; the CA file is required. There is no option for a weaker mode.
- The script contains no password and the guard `scripts/check_backup_script.mjs` (part of `check.ps1`) fails if a
  password, a weaker TLS mode, the owner account or an unsafe delete ever appears in it.
- Retention only deletes files named `natra-*.dump` (and their `.json` / `.partial`), nothing else in the folders.
- Rows are never hard-deleted, so the counts in the manifest only grow: after a restore (task P5-13) every table's
  count must lie between `rows_before` and `rows_after`.

## Restore drill (P5-13): prove the backup works

A backup you have never restored is only a hope. Do this once after the first backup, and again every few months.

1. Have a **scratch** PostgreSQL server you control (local install or Docker) and a line for it in `pgpass.conf`
   (`localhost:5432:*:postgres:THE_PASSWORD`). The live Raff database is never used for this.
2. Run (the newest dump in the folder is used; add `-DumpFile <file>` to pick one, and try the copy from the
   **second** location at least once):
   `.\scripts\restore_drill.ps1 -Folder <backup folder> -ScratchDb natra_drill -Recreate`
3. It checks the dump against its manifest (SHA-256), recreates `natra_drill`, restores with
   `pg_restore --no-owner --no-acl --exit-on-error`, then compares **every table's row count** and the schema version
   with the manifest. Because rows are never hard-deleted, each restored count must lie between `rows_before` and
   `rows_after` (equal when nobody sold anything during the dump).
4. Verify: the last line says `RESTORE DRILL PASSED`. Exit codes: 0 passed, 1 setup or safety refusal, 2 restore
   failed, 3 totals differ (do not trust that backup until explained).

Safety fences (checked by `scripts/check_backup_script.mjs`): the scratch database name must contain `scratch`,
`drill`, `restore` or `test`; the live database (`NATRA_PG_HOST`/`NATRA_PG_PORT`/`NATRA_PG_DB`) is refused; the only
`DROP DATABASE` is the scratch one; a non-local scratch server needs the CA file and `verify-full`.

For a REAL restore (disaster): restore into a new empty database, then run `postgres/009_roles.sql`, `010_grants.sql`,
`011_licensing_role.sql` and `postgres/ops/backup_role.sql` again (the dump has no owners or privileges, so it restores
anywhere), point the app at it (Settings > Sync) and check `schema_version` is 27. Take a fresh dump of whatever is left
of the old database first.
