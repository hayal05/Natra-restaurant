-- Test for postgres/008_devices.sql (P2-08). Needs 001-008 applied.
-- Runs in a transaction that is rolled back.
-- Run: psql -v ON_ERROR_STOP=1 -f postgres/tests/008_devices_test.sql
BEGIN;

INSERT INTO restaurants (id) VALUES ('11111111-1111-4111-8111-111111111111');
INSERT INTO devices (id, restaurant_id)
VALUES ('aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa', '11111111-1111-4111-8111-111111111111');

DO $$
DECLARE d devices%ROWTYPE;
BEGIN
    SELECT * INTO d FROM devices WHERE id = 'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa';
    IF d.last_cursor <> 0 THEN RAISE EXCEPTION 'cursor default is %', d.last_cursor; END IF;
    IF d.first_seen_at IS NULL OR d.last_seen_at IS NULL THEN RAISE EXCEPTION 'timestamps missing'; END IF;

    -- cursor and last_seen can move forward
    UPDATE devices SET last_cursor = 42, last_seen_at = now() WHERE id = d.id;
    IF (SELECT last_cursor FROM devices WHERE id = d.id) <> 42 THEN RAISE EXCEPTION 'cursor not updated'; END IF;

    -- bad rows
    BEGIN
        UPDATE devices SET last_cursor = -1 WHERE id = d.id;
        RAISE EXCEPTION 'negative cursor accepted';
    EXCEPTION WHEN check_violation THEN NULL; END;
    BEGIN
        INSERT INTO devices (id, restaurant_id) VALUES (d.id, d.restaurant_id);
        RAISE EXCEPTION 'duplicate device id accepted';
    EXCEPTION WHEN unique_violation THEN NULL; END;
    BEGIN
        INSERT INTO devices (id, restaurant_id)
        VALUES ('bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb', '99999999-9999-4999-8999-999999999999');
        RAISE EXCEPTION 'unknown restaurant accepted';
    EXCEPTION WHEN foreign_key_violation THEN NULL; END;

    IF NOT EXISTS (SELECT 1 FROM pg_indexes WHERE tablename = 'devices' AND indexname = 'ix_devices_restaurant_id') THEN
        RAISE EXCEPTION 'index missing';
    END IF;
    IF schema_version() < 8 THEN RAISE EXCEPTION 'schema_version() < 8'; END IF;
    RAISE NOTICE '008_devices_test: all checks passed';
END $$;

ROLLBACK;
