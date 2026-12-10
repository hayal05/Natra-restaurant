-- 034_drop_turso_columns.sql
-- The Turso/libSQL sync is replaced by the Raff PostgreSQL sync (docs/OFFLINE_SYNC_PLAN.md).
-- Its two settings columns are no longer read or written by anything, so they go.
-- The connection fields of the new sync (host, port, db, user, ssl mode) are added in P3-05;
-- the password never goes into SQLite (it lives in the OS credential store).
--
-- `settings.sync_enabled` stays: it is the per-device on/off switch of the new sync as well.
-- DROP COLUMN needs SQLite 3.35+ (rusqlite 0.31 "bundled" ships 3.45). Neither column is
-- indexed, in a CHECK, or used by a trigger or view, which is what DROP COLUMN requires.
-- Any token an existing install had stored is discarded with the column.
-- Depends on: 001_initial.sql (settings table).

ALTER TABLE settings DROP COLUMN turso_url;
ALTER TABLE settings DROP COLUMN turso_auth_token;
