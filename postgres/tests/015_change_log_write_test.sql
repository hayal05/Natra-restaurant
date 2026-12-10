-- Test for postgres/015_change_log_write.sql (P2-15). Owner/superuser, after 001-015. Rolled back.
-- Run: psql -v ON_ERROR_STOP=1 -f postgres/tests/015_change_log_write_test.sql
BEGIN;
DO $$
DECLARE
    r  constant text := '11111111-1111-4111-8111-111111111111';
    r2 constant text := '22222222-2222-4222-8222-222222222222';
    da constant text := 'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa';
    dc constant text := 'cccccccc-cccc-4ccc-8ccc-cccccccccccc';
    w  constant text := '0000000A-0000-4000-8000-000000000001';   -- upper-case on purpose
    c  constant text := 'c1000000-0000-4000-8000-000000000001';
    batch jsonb; res jsonb; res2 jsonb; n int; s1 bigint; s2 bigint; s3 bigint; lg record;
BEGIN
    batch := jsonb_build_object('restaurant_id', r, 'device_id', da, 'entries', jsonb_build_array(
        jsonb_build_object('queue_id', 1, 'table_name', 'categories', 'operation', 'insert', 'record_id', c,
            'payload', jsonb_build_object('id', c, 'name', 'Drinks', 'created_at', '2026-12-08 08:00:00', 'updated_at', '2026-12-08 08:00:00')),
        jsonb_build_object('queue_id', 2, 'table_name', 'waiters', 'operation', 'insert', 'record_id', w,
            'payload', jsonb_build_object('id', w, 'full_name', 'Abel', 'is_active', 1, 'updated_at', '2026-12-08 10:00:00')),
        -- bad entry: must not be logged
        jsonb_build_object('queue_id', 3, 'table_name', 'items', 'operation', 'insert', 'record_id', '11000000-0000-4000-8000-000000000001',
            'payload', jsonb_build_object('id', '11000000-0000-4000-8000-000000000001', 'category_id', 'c1000000-0000-4000-8000-0000000000ff',
                'name', 'X', 'type', 'ready_made', 'purchase_cost', 1, 'selling_price', 2, 'updated_at', '2026-12-08 08:00:00'))));

    -- 1. applied entries are logged in order with increasing seq; the error is not
    res := push_changes(batch);
    IF (res->>'errors')::int <> 1 THEN RAISE EXCEPTION '1 batch: %', res; END IF;
    s1 := (res->'results'->0->>'seq')::bigint; s2 := (res->'results'->1->>'seq')::bigint;
    IF s1 IS NULL OR s2 IS NULL OR s2 <= s1 THEN RAISE EXCEPTION '1 seq not increasing: % %', s1, s2; END IF;
    IF res->'results'->2->>'seq' IS NOT NULL THEN RAISE EXCEPTION '1 error entry has a seq'; END IF;
    SELECT count(*) INTO n FROM change_log WHERE restaurant_id = r::uuid;
    IF n <> 2 THEN RAISE EXCEPTION '1 expected 2 log rows, got %', n; END IF;

    -- 2. content of a log row
    SELECT * INTO lg FROM change_log WHERE seq = s2;
    IF lg.table_name <> 'waiters' OR lg.op <> 'insert' OR lg.record_id <> lower(w) OR lg.device_id <> da::uuid THEN
        RAISE EXCEPTION '2 log row: %', to_jsonb(lg); END IF;
    IF lg.payload->>'restaurant_id' <> r OR lg.payload->>'device_id' <> da OR lg.payload->>'id' <> lower(w)
       OR lg.payload->>'full_name' <> 'Abel' THEN RAISE EXCEPTION '2 payload: %', lg.payload; END IF;

    -- 3. replay adds nothing
    res2 := push_changes(batch);
    IF (SELECT count(*) FROM change_log WHERE restaurant_id = r::uuid) <> 2 THEN RAISE EXCEPTION '3 replay logged'; END IF;
    IF res2->'results'->0->>'seq' IS NOT NULL THEN RAISE EXCEPTION '3 ignored entry has a seq'; END IF;

    -- 4. an older entry (ignored) is not logged; a newer one is, with a higher seq
    res := push_changes(jsonb_build_object('restaurant_id', r, 'device_id', da, 'entries', jsonb_build_array(
        jsonb_build_object('table_name', 'waiters', 'operation', 'update', 'record_id', w,
            'payload', jsonb_build_object('id', w, 'full_name', 'OLD', 'updated_at', '2026-12-08 09:00:00')))));
    IF res->'results'->0->>'code' <> 'older_than_server' OR (SELECT count(*) FROM change_log WHERE restaurant_id = r::uuid) <> 2 THEN
        RAISE EXCEPTION '4a older logged: %', res; END IF;
    res := push_changes(jsonb_build_object('restaurant_id', r, 'device_id', da, 'entries', jsonb_build_array(
        jsonb_build_object('table_name', 'waiters', 'operation', 'update', 'record_id', w,
            'payload', jsonb_build_object('id', w, 'full_name', 'Abel 2', 'updated_at', '2026-12-08 11:00:00')))));
    s3 := (res->'results'->0->>'seq')::bigint;
    IF s3 IS NULL OR s3 <= s2 THEN RAISE EXCEPTION '4b seq not monotonic: % %', s2, s3; END IF;

    -- 5. soft delete via "delete" is logged as op delete
    res := push_changes(jsonb_build_object('restaurant_id', r, 'device_id', da, 'entries', jsonb_build_array(
        jsonb_build_object('table_name', 'waiters', 'operation', 'delete', 'record_id', w,
            'payload', jsonb_build_object('id', w, 'full_name', 'Abel 2', 'updated_at', '2026-12-08 12:00:00', 'deleted_at', '2026-12-08 12:00:00')))));
    IF NOT EXISTS (SELECT 1 FROM change_log WHERE seq = (res->'results'->0->>'seq')::bigint AND op = 'delete' AND payload->>'deleted_at' IS NOT NULL) THEN
        RAISE EXCEPTION '5 delete not logged: %', res; END IF;

    -- 6. another restaurant: own log, refused entry (foreign id) not logged
    res := push_changes(jsonb_build_object('restaurant_id', r2, 'device_id', dc, 'entries', jsonb_build_array(
        jsonb_build_object('table_name', 'waiters', 'operation', 'update', 'record_id', w,
            'payload', jsonb_build_object('id', w, 'full_name', 'Hijack', 'updated_at', '2030-01-01 00:00:00')))));
    IF res->'results'->0->>'code' <> 'id_belongs_to_other_restaurant' OR (SELECT count(*) FROM change_log WHERE restaurant_id = r2::uuid) <> 0 THEN
        RAISE EXCEPTION '6 cross restaurant: %', res; END IF;

    -- 7. seq is strictly increasing over the whole restaurant log, in insertion order
    IF EXISTS (SELECT 1 FROM (SELECT seq, lag(seq) OVER (ORDER BY created_at, seq) p FROM change_log WHERE restaurant_id = r::uuid) x
               WHERE p IS NOT NULL AND seq <= p) THEN RAISE EXCEPTION '7 seq order'; END IF;
END $$;

SET LOCAL ROLE natra_app;
DO $$ BEGIN
    BEGIN PERFORM 1 FROM change_log; RAISE EXCEPTION 'natra_app can read change_log';
    EXCEPTION WHEN insufficient_privilege THEN NULL; END;
    IF NOT (push_changes(jsonb_build_object('restaurant_id', '11111111-1111-4111-8111-111111111111',
        'device_id', 'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa', 'entries', '[]'::jsonb))->>'ok')::boolean THEN
        RAISE EXCEPTION 'natra_app cannot call push_changes'; END IF;
END $$;
RESET ROLE;

DO $$ BEGIN
    IF schema_version() < 15 THEN RAISE EXCEPTION 'schema_version() < 15'; END IF;
    RAISE NOTICE '015_change_log_write_test: all checks passed';
END $$;
ROLLBACK;
