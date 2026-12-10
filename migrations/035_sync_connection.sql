-- 035_sync_connection.sql
-- Where this device syncs to (P3-05): the NON-secret connection fields of the cloud database.
-- The password is NOT stored here, in any column or any backup: it lives in the OS credential
-- store (Windows Credential Manager) through the `keyring` crate (sync/credentials.rs).
--
-- TLS is always on and always verified against the imported CA (P3-10), so there is no
-- "ssl mode" column: a setting that could switch verification off must not exist.
--
-- All five are per-device (like sync_enabled): they never leave the device (sync/record.rs
-- drops every `sync_*` settings column from payloads). NULL = not configured.
-- Depends on: 001_initial.sql (settings table).

ALTER TABLE settings ADD COLUMN sync_host TEXT;
ALTER TABLE settings ADD COLUMN sync_port INTEGER CHECK (sync_port IS NULL OR sync_port BETWEEN 1 AND 65535);
ALTER TABLE settings ADD COLUMN sync_dbname TEXT;
ALTER TABLE settings ADD COLUMN sync_user TEXT;
