-- Test for postgres/006_change_log.sql (P2-06). Needs 001-006 applied.
-- Everything runs in one transaction that is rolled back.
-- Run: psql -v ON_ERROR_STOP=1 -f postgres/tests/006_change_log_test.sql
-- Success prints "NOTICE: 006_change_log_test: all checks passed".
BEGIN;

INSERT INTO restaurants (id) VALUES
    ('11111111-1111-4111-8111-111111111111'),
    ('22222222-2222-4222-8222-222222222222');

-- 1. Inserts work and seq is strictly increasing.
INSERT INTO change_log (restaurant_id, table_name, record_id, op, payload, device_id) VALUES
    ('11111111-1111-4111-8111-111111111111', 'waiters', 'w-1', 'insert', '{"id":"w-1"}', NULL),
    ('11111111-1111-4111-8111-111111111111', 'waiters', 'w-1', 'update', '{"id":"w-1","is_active":0}', NULL),
    ('22222222-2222-4222-8222-222222222222', 'items',   'i-1', 'insert', '{"id":"i-1"}', NULL);

DO $$
DECLARE n int; mono boolean;
BEGIN
    SELECT count(*) INTO n FROM change_log;
    IF n <> 3 THEN RAISE EXCEPTION 'expected 3 rows, got %', n; END IF;
    SELECT bool_and(seq > prev) INTO mono FROM (
        SELECT seq, lag(seq) OVER (ORDER BY seq) AS prev FROM change_log) t WHERE prev IS NOT NULL;
    IF NOT mono THEN RAISE EXCEPTION 'seq not increasing'; END IF;
    IF (SELECT count(*) FROM change_log WHERE restaurant_id = '11111111-1111-4111-8111-111111111111') <> 2 THEN
        RAISE EXCEPTION 'restaurant filter wrong';
    END IF;
    IF (SELECT created_at FROM change_log LIMIT 1) IS NULL THEN RAISE EXCEPTION 'created_at default missing'; END IF;
END $$;

-- 2. Bad rows are refused (each in its own savepoint).
DO $$
DECLARE bad text[] := ARRAY[
    $q$INSERT INTO change_log (restaurant_id, table_name, record_id, op, payload) VALUES ('11111111-1111-4111-8111-111111111111','nope','x','insert','{}')$q$,
    $q$INSERT INTO change_log (restaurant_id, table_name, record_id, op, payload) VALUES ('11111111-1111-4111-8111-111111111111','waiters','x','upsert','{}')$q$,
    $q$INSERT INTO change_log (restaurant_id, table_name, record_id, op, payload) VALUES ('11111111-1111-4111-8111-111111111111','waiters','','insert','{}')$q$,
    $q$INSERT INTO change_log (restaurant_id, table_name, record_id, op, payload) VALUES ('11111111-1111-4111-8111-111111111111','waiters','x','insert','[]')$q$,
    $q$INSERT INTO change_log (restaurant_id, table_name, record_id, op, payload) VALUES ('11111111-1111-4111-8111-111111111111','waiters','x','insert',NULL)$q$,
    $q$INSERT INTO change_log (restaurant_id, table_name, record_id, op, payload) VALUES ('33333333-3333-4333-8333-333333333333','waiters','x','insert','{}')$q$];
    s text; refused int := 0;
BEGIN
    FOREACH s IN ARRAY bad LOOP
        BEGIN
            EXECUTE s;
        EXCEPTION WHEN check_violation OR not_null_violation OR foreign_key_violation THEN
            refused := refused + 1;
        END;
    END LOOP;
    IF refused <> array_length(bad, 1) THEN
        RAISE EXCEPTION 'only % of % bad rows were refused', refused, array_length(bad, 1);
    END IF;
END $$;

-- 3. The pull index exists.
DO $$
BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_indexes WHERE tablename = 'change_log' AND indexname = 'ix_change_log_rest_seq') THEN
        RAISE EXCEPTION 'ix_change_log_rest_seq missing';
    END IF;
    RAISE NOTICE '006_change_log_test: all checks passed';
END $$;

ROLLBACK;
