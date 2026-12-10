-- Test for postgres/012_push_changes.sql (P2-12). Run as the owner/superuser
-- after 001-012 (still passes after 013, which replaces the stub) (SET ROLE note as in the 009 test). Rolled back.
-- Run: psql -v ON_ERROR_STOP=1 -f postgres/tests/012_push_changes_test.sql
BEGIN;

DO $$
DECLARE
    r  constant text := '11111111-1111-4111-8111-111111111111';
    d  constant text := 'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa';
    w  constant text := 'cccccccc-cccc-4ccc-8ccc-cccccccccccc';
    res jsonb; n int;
BEGIN
    -- 1. Empty batch returns ok and registers restaurant + device.
    res := push_changes(jsonb_build_object('restaurant_id', r, 'device_id', d, 'entries', '[]'::jsonb));
    IF NOT (res->>'ok')::boolean OR (res->>'count')::int <> 0 OR jsonb_array_length(res->'results') <> 0 THEN
        RAISE EXCEPTION 'empty batch: %', res; END IF;
    IF NOT EXISTS (SELECT 1 FROM restaurants WHERE id = r::uuid AND first_device_id = d::uuid) THEN
        RAISE EXCEPTION 'restaurant not registered'; END IF;
    IF NOT EXISTS (SELECT 1 FROM devices WHERE id = d::uuid AND restaurant_id = r::uuid) THEN
        RAISE EXCEPTION 'device not registered'; END IF;
    -- calling again just refreshes the device
    res := push_changes(jsonb_build_object('restaurant_id', r, 'device_id', d, 'entries', '[]'::jsonb));
    IF NOT (res->>'ok')::boolean THEN RAISE EXCEPTION 'second empty batch: %', res; END IF;
    SELECT count(*) INTO n FROM devices WHERE id = d::uuid;
    IF n <> 1 THEN RAISE EXCEPTION 'device duplicated'; END IF;

    -- 2. Batch-level failures write nothing and name the code.
    IF push_changes('[]'::jsonb)->>'error' <> 'invalid_batch' THEN RAISE EXCEPTION 'array batch'; END IF;
    IF push_changes(NULL)->>'error' <> 'invalid_batch' THEN RAISE EXCEPTION 'null batch'; END IF;
    IF push_changes('{"device_id":"x","entries":[]}')->>'error' <> 'invalid_restaurant_id' THEN RAISE EXCEPTION 'no restaurant'; END IF;
    IF push_changes(jsonb_build_object('restaurant_id', 'nope', 'device_id', d, 'entries', '[]'::jsonb))->>'error' <> 'invalid_restaurant_id' THEN RAISE EXCEPTION 'bad restaurant'; END IF;
    IF push_changes(jsonb_build_object('restaurant_id', r, 'entries', '[]'::jsonb))->>'error' <> 'invalid_device_id' THEN RAISE EXCEPTION 'no device'; END IF;
    IF push_changes(jsonb_build_object('restaurant_id', r, 'device_id', d))->>'error' <> 'invalid_entries' THEN RAISE EXCEPTION 'no entries'; END IF;
    IF push_changes(jsonb_build_object('restaurant_id', r, 'device_id', d, 'entries', '{}'::jsonb))->>'error' <> 'invalid_entries' THEN RAISE EXCEPTION 'entries object'; END IF;
    IF push_changes(jsonb_build_object('restaurant_id', r, 'device_id', d,
         'entries', (SELECT jsonb_agg('{}'::jsonb) FROM generate_series(1, 1001))))->>'error' <> 'batch_too_large' THEN RAISE EXCEPTION 'too large'; END IF;

    -- 3. A device of another restaurant is refused and nothing is registered.
    res := push_changes(jsonb_build_object('restaurant_id', '22222222-2222-4222-8222-222222222222', 'device_id', d, 'entries', '[]'::jsonb));
    IF res->>'error' <> 'device_belongs_to_other_restaurant' THEN RAISE EXCEPTION 'foreign device: %', res; END IF;
    IF EXISTS (SELECT 1 FROM restaurants WHERE id = '22222222-2222-4222-8222-222222222222') THEN
        RAISE EXCEPTION 'restaurant 2 was created by a refused push'; END IF;

    -- 4. Entries: one result each, in order, queue_id echoed; valid ones are
    --    "not_implemented" (skeleton), bad ones "invalid_entry".
    res := push_changes(jsonb_build_object('restaurant_id', r, 'device_id', d, 'entries', jsonb_build_array(
        jsonb_build_object('queue_id', 7, 'table_name', 'waiters', 'operation', 'insert', 'record_id', w,
                           'payload', jsonb_build_object('id', w, 'full_name', 'Abel', 'restaurant_id', r)),
        jsonb_build_object('queue_id', 8, 'table_name', 'waiters', 'operation', 'update', 'record_id', upper(w),
                           'payload', jsonb_build_object('id', w, 'restaurant_id', NULL)),
        jsonb_build_object('queue_id', 9, 'table_name', 'settings', 'operation', 'update', 'record_id', '1',
                           'payload', jsonb_build_object('id', 1, 'restaurant_id', r)),
        jsonb_build_object('queue_id', 10, 'table_name', 'nope', 'operation', 'insert', 'record_id', w, 'payload', '{}'::jsonb),
        jsonb_build_object('queue_id', 11, 'table_name', 'waiters', 'operation', 'upsert', 'record_id', w, 'payload', '{}'::jsonb),
        jsonb_build_object('queue_id', 12, 'table_name', 'waiters', 'operation', 'insert', 'record_id', 'not-a-uuid', 'payload', '{}'::jsonb),
        jsonb_build_object('queue_id', 13, 'table_name', 'waiters', 'operation', 'insert', 'record_id', w, 'payload', '[]'::jsonb),
        jsonb_build_object('queue_id', 14, 'table_name', 'waiters', 'operation', 'insert', 'record_id', w,
                           'payload', jsonb_build_object('id', 'dddddddd-dddd-4ddd-8ddd-dddddddddddd')),
        jsonb_build_object('queue_id', 15, 'table_name', 'waiters', 'operation', 'insert', 'record_id', w,
                           'payload', jsonb_build_object('id', w, 'restaurant_id', '22222222-2222-4222-8222-222222222222')),
        jsonb_build_object('queue_id', 16, 'table_name', 'settings', 'operation', 'update', 'record_id', '2',
                           'payload', jsonb_build_object('id', 2, 'restaurant_id', r)),
        jsonb_build_object('queue_id', 17, 'table_name', 'settings', 'operation', 'update', 'record_id', '1',
                           'payload', jsonb_build_object('id', 1)),
        '"junk"'::jsonb)));
    IF NOT (res->>'ok')::boolean OR (res->>'count')::int <> 12 OR (res->>'errors')::int <> 12 THEN
        RAISE EXCEPTION 'entries batch: %', res; END IF;
    FOR n IN 0..11 LOOP
        IF (res->'results'->n->>'index')::int <> n THEN RAISE EXCEPTION 'index order at %', n; END IF;
    END LOOP;
    -- Well-formed but incomplete payloads: the stub (012 alone) answers not_implemented; after 013 the
    -- real apply answers invalid_value (no updated_at / full_name). Either way: NOT invalid_entry, still an error.
    IF res->'results'->0->>'queue_id' <> '7' OR res->'results'->0->>'code' NOT IN ('not_implemented', 'invalid_value') THEN RAISE EXCEPTION 'result 0: %', res->'results'->0; END IF;
    IF res->'results'->1->>'code' NOT IN ('not_implemented', 'invalid_value') THEN RAISE EXCEPTION 'upper-case id / null restaurant should pass shape: %', res->'results'->1; END IF;
    IF res->'results'->2->>'code' <> 'not_implemented' THEN RAISE EXCEPTION 'settings entry: %', res->'results'->2; END IF;
    FOR n IN 3..11 LOOP
        IF res->'results'->n->>'code' <> 'invalid_entry' THEN RAISE EXCEPTION 'result % should be invalid_entry: %', n, res->'results'->n; END IF;
    END LOOP;
    IF res->'results'->11->>'queue_id' IS NOT NULL THEN RAISE EXCEPTION 'junk entry has queue_id'; END IF;

    -- 5. None of these entries is valid, so nothing was written to business tables or the log.
    IF (SELECT count(*) FROM waiters) <> 0 OR (SELECT count(*) FROM change_log) <> 0 THEN
        RAISE EXCEPTION 'a refused entry wrote data'; END IF;
END $$;

-- 6. natra_app can call push_changes and nothing behind it.
SET LOCAL ROLE natra_app;
DO $$
DECLARE s text; refused int := 0;
    stmts text[] := ARRAY[
        'SELECT push_validate_entry(''{}''::jsonb, gen_random_uuid())',
        'SELECT push_apply_entry(gen_random_uuid(), gen_random_uuid(), ''{}''::jsonb)',
        'SELECT * FROM devices'];
BEGIN
    IF NOT (push_changes(jsonb_build_object('restaurant_id', '11111111-1111-4111-8111-111111111111',
            'device_id', 'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa', 'entries', '[]'::jsonb))->>'ok')::boolean THEN
        RAISE EXCEPTION 'natra_app cannot call push_changes'; END IF;
    FOREACH s IN ARRAY stmts LOOP
        BEGIN EXECUTE s; RAISE EXCEPTION 'natra_app was allowed: %', s;
        EXCEPTION WHEN insufficient_privilege THEN refused := refused + 1; END;
    END LOOP;
    IF refused <> 3 THEN RAISE EXCEPTION 'only % refused', refused; END IF;
END $$;
RESET ROLE;

DO $$ BEGIN
    IF schema_version() < 12 THEN RAISE EXCEPTION 'schema_version() < 12'; END IF;
    RAISE NOTICE '012_push_changes_test: all checks passed';
END $$;
ROLLBACK;
