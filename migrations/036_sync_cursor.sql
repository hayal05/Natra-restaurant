-- 036_sync_cursor.sql
-- The per-device PULL cursor (P3-16): the server `seq` of the last change this device has
-- applied locally. The next pull asks for changes AFTER it (`pull_changes(since, ...)`).
--
-- 0 = nothing pulled yet (a new or just-joined device starts here and pulls everything).
-- It lives in `settings` (one row, same file as the data, so it is part of every backup and of
-- the same SQLite transaction as the applied changes, P3-21) and is per-device like the other
-- `sync_*` columns: sync/record.rs drops every `sync_*` column from payloads, so it never
-- leaves the device and is never queued.
-- Replaces the old timestamp cursor `sync_meta.last_synced_at` (Turso era), which is no longer
-- read; the row stays in `sync_meta` so older databases keep a consistent shape.
-- Depends on: 001_initial.sql (settings table).

ALTER TABLE settings ADD COLUMN sync_cursor INTEGER NOT NULL DEFAULT 0 CHECK (sync_cursor >= 0);
