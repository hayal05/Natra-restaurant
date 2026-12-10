-- NATRA cloud schema, step 8 (P2-08): devices. One row per installed copy of
-- the app that has synced. Records when it was last seen and how far it has
-- pulled, so the owner can spot a device that stopped syncing and (retention,
-- P5-09) so old change_log rows are never purged past the slowest device.
--
-- Run: psql -v ON_ERROR_STOP=1 -f postgres/008_devices.sql  (after 001-007)
-- Safe to run again.
-- Test: psql -v ON_ERROR_STOP=1 -f postgres/tests/008_devices_test.sql
--
-- id is the local settings.device_id (UUIDv7, generated once per install; a
-- restored backup gets a NEW one). The primary key is the id alone, so
-- register/touch functions (P2-12/P2-16) must check that an existing row
-- belongs to the SAME restaurant and refuse otherwise: a device id must never
-- move between restaurants.
-- last_cursor is the highest change_log.seq the device has confirmed pulling.
-- It has no foreign key to change_log (old log rows may be purged).

CREATE TABLE IF NOT EXISTS devices (
    id             uuid        PRIMARY KEY,
    restaurant_id  uuid        NOT NULL REFERENCES restaurants(id),
    first_seen_at  timestamptz NOT NULL DEFAULT now(),
    last_seen_at   timestamptz NOT NULL DEFAULT now(),
    last_cursor    bigint      NOT NULL DEFAULT 0 CHECK (last_cursor >= 0)
);

CREATE INDEX IF NOT EXISTS ix_devices_restaurant_id
    ON devices (restaurant_id);

COMMENT ON TABLE  devices IS 'Installed app copies that have synced; id = local settings.device_id.';
COMMENT ON COLUMN devices.last_cursor IS 'Highest change_log.seq this device confirmed pulling (0 = nothing yet).';
COMMENT ON COLUMN devices.last_seen_at IS 'Last time the device called a sync function.';

INSERT INTO schema_version (version, name) VALUES (8, '008_devices')
ON CONFLICT (version) DO NOTHING;
