-- 015_device_id.sql
-- Every installation gets a permanent random id (UUIDv7) the first time it runs.
-- Sync (later phases) stamps each change with it so a device can tell its own
-- changes from other devices' changes.
--
-- Nullable on purpose: the value is generated in Rust at startup
-- (settings_service::ensure_device_id), because SQLite cannot generate a UUID
-- in a column default. Never copied between machines: a restored backup that
-- lands on a different PC must get a new id (handled when sync is built).
--
-- Depends on: 001_initial.sql (settings table).

ALTER TABLE settings ADD COLUMN device_id TEXT;
