-- Test for postgres/017_tenant_restrict.sql (P2-17). Owner/superuser, after 001-017. Rolled back.
-- Run: psql -v ON_ERROR_STOP=1 -f postgres/tests/017_tenant_restrict_test.sql
BEGIN;
CREATE FUNCTION pg_temp.p1(r text, d text, tbl text, op text, id text, pl jsonb) RETURNS jsonb
LANGUAGE sql AS $$
    SELECT push_changes(jsonb_build_object('restaurant_id', r, 'device_id', d, 'entries',
        jsonb_build_array(jsonb_build_object('table_name', tbl, 'operation', op, 'record_id', id,
            'payload', jsonb_build_object('id', id) || pl))))->'results'->0
$$;
DO $$
DECLARE
    r1 constant text := '11111111-1111-4111-8111-111111111111';
    r2 constant text := '22222222-2222-4222-8222-222222222222';
    a1 constant text := 'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa';   -- restaurant 1
    b1 constant text := 'bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb';   -- restaurant 1
    a2 constant text := 'cccccccc-cccc-4ccc-8ccc-cccccccccccc';   -- restaurant 2
    ghost constant text := 'eeeeeeee-eeee-4eee-8eee-eeeeeeeeeeee'; -- registered nowhere
    w  constant text := '00000000-0000-4000-8000-000000000001';
    w2 constant text := '00000000-0000-4000-8000-000000000002';
    w3 constant text := '00000000-0000-4000-8000-000000000003';
    w4 constant text := '00000000-0000-4000-8000-000000000004';
    c  constant text := 'c1000000-0000-4000-8000-000000000001';
    i  constant text := '11000000-0000-4000-8000-000000000001';
    res jsonb; n int; log1 bigint; bad text;
BEGIN
    -- restaurant 1 owns a waiter, a category and an item; both its devices are registered
    PERFORM push_changes(jsonb_build_object('restaurant_id', r1, 'device_id', b1, 'entries', '[]'::jsonb));
    PERFORM pg_temp.p1(r1, a1, 'waiters', 'insert', w, jsonb_build_object('full_name', 'Abel', 'updated_at', '2026-12-08 08:00:00'));
    PERFORM pg_temp.p1(r1, a1, 'categories', 'insert', c, jsonb_build_object('name', 'Drinks', 'updated_at', '2026-12-08 08:00:00'));
    PERFORM pg_temp.p1(r1, a1, 'items', 'insert', i, jsonb_build_object('category_id', c, 'name', 'Cola', 'type', 'ready_made',
        'purchase_cost', 1, 'selling_price', 2, 'updated_at', '2026-12-08 08:00:00'));
    SELECT count(*) INTO log1 FROM change_log WHERE restaurant_id = r1::uuid;
    IF log1 <> 3 THEN RAISE EXCEPTION 'setup: % log rows', log1; END IF;

    -- 1. restaurant 2 cannot overwrite, delete or replay any of restaurant 1's rows (newer timestamps, all 3 tables)
    res := pg_temp.p1(r2, a2, 'waiters', 'update', w, jsonb_build_object('full_name', 'Hijack', 'updated_at', '2031-01-01 00:00:00'));
    IF res->>'code' <> 'id_belongs_to_other_restaurant' THEN RAISE EXCEPTION '1a: %', res; END IF;
    res := pg_temp.p1(r2, a2, 'categories', 'update', c, jsonb_build_object('name', 'Hijack', 'updated_at', '2031-01-01 00:00:00'));
    IF res->>'code' <> 'id_belongs_to_other_restaurant' THEN RAISE EXCEPTION '1b: %', res; END IF;
    res := pg_temp.p1(r2, a2, 'items', 'delete', i, jsonb_build_object('name', 'Cola', 'type', 'ready_made', 'purchase_cost', 1,
        'selling_price', 2, 'updated_at', '2031-01-01 00:00:00', 'deleted_at', '2031-01-01 00:00:00'));
    IF res->>'code' <> 'id_belongs_to_other_restaurant' THEN RAISE EXCEPTION '1c: %', res; END IF;
    -- an identical replay of restaurant 1's own row from restaurant 2 is refused too, not "already applied"
    res := pg_temp.p1(r2, a2, 'waiters', 'update', w, jsonb_build_object('full_name', 'Abel', 'updated_at', '2026-12-08 08:00:00'));
    IF res->>'code' <> 'id_belongs_to_other_restaurant' THEN RAISE EXCEPTION '1d: %', res; END IF;
    IF (SELECT full_name FROM waiters WHERE id = w::uuid) <> 'Abel' OR (SELECT name FROM categories WHERE id = c::uuid) <> 'Drinks'
       OR (SELECT deleted_at FROM items WHERE id = i::uuid) IS NOT NULL THEN RAISE EXCEPTION '1 a foreign write got through'; END IF;
    IF (SELECT count(*) FROM change_log WHERE restaurant_id = r1::uuid) <> log1 OR (SELECT count(*) FROM change_log WHERE restaurant_id = r2::uuid) <> 0 THEN
        RAISE EXCEPTION '1 the log changed'; END IF;

    -- 2. restaurant 2 cannot point an item at restaurant 1's category, nor pull restaurant 1's log
    res := pg_temp.p1(r2, a2, 'items', 'insert', '11000000-0000-4000-8000-000000000002', jsonb_build_object('category_id', c,
        'name', 'X', 'type', 'ready_made', 'purchase_cost', 1, 'selling_price', 2, 'updated_at', '2026-12-08 08:00:00'));
    IF res->>'code' <> 'unknown_category' THEN RAISE EXCEPTION '2a: %', res; END IF;
    IF (pull_changes(r2::uuid, a2::uuid, 0)->>'count')::int <> 0 THEN RAISE EXCEPTION '2b restaurant 2 pulled data'; END IF;
    IF pull_changes(r2::uuid, a1::uuid, 0)->>'error' <> 'device_belongs_to_other_restaurant' THEN RAISE EXCEPTION '2c'; END IF;
    IF pull_changes(r1::uuid, a2::uuid, 0)->>'error' <> 'device_belongs_to_other_restaurant' THEN RAISE EXCEPTION '2d'; END IF;

    -- 3. a payload may not carry another restaurant's id (012) ...
    res := pg_temp.p1(r2, a2, 'waiters', 'insert', w2, jsonb_build_object('full_name', 'Z', 'restaurant_id', r1, 'updated_at', '2026-12-08 08:00:00'));
    IF res->>'code' <> 'invalid_entry' THEN RAISE EXCEPTION '3a: %', res; END IF;

    -- 4. ... and a payload device_id only counts if that device belongs to the same restaurant
    res := pg_temp.p1(r1, a1, 'waiters', 'insert', w2, jsonb_build_object('full_name', 'Own', 'device_id', b1, 'updated_at', '2026-12-08 08:00:00'));
    IF res->>'status' <> 'applied' OR (SELECT device_id FROM waiters WHERE id = w2::uuid) <> b1::uuid THEN RAISE EXCEPTION '4a same-restaurant device kept: %', res; END IF;
    res := pg_temp.p1(r1, a1, 'waiters', 'insert', w3, jsonb_build_object('full_name', 'Forged', 'device_id', a2, 'updated_at', '2026-12-08 08:00:00'));
    IF res->>'status' <> 'applied' OR (SELECT device_id FROM waiters WHERE id = w3::uuid) <> a1::uuid THEN RAISE EXCEPTION '4b other restaurant device not replaced: %', res; END IF;
    IF (SELECT device_id FROM change_log WHERE seq = (res->>'seq')::bigint) <> a1::uuid
       OR (SELECT payload->>'device_id' FROM change_log WHERE seq = (res->>'seq')::bigint) <> a1 THEN RAISE EXCEPTION '4b log keeps the forged device'; END IF;
    res := pg_temp.p1(r1, a1, 'waiters', 'insert', w4, jsonb_build_object('full_name', 'Ghost', 'device_id', ghost, 'updated_at', '2026-12-08 08:00:00'));
    IF (SELECT device_id FROM waiters WHERE id = w4::uuid) <> a1::uuid THEN RAISE EXCEPTION '4c unknown device not replaced'; END IF;
    -- B pushes a row claiming device A: the row says A (same restaurant, allowed) but the LOG says B, so A still pulls it
    PERFORM pg_temp.p1(r1, b1, 'waiters', 'update', w2, jsonb_build_object('full_name', 'Own B', 'device_id', a1, 'updated_at', '2026-12-08 09:00:00'));
    IF NOT EXISTS (SELECT 1 FROM jsonb_array_elements(pull_changes(r1::uuid, a1::uuid, 0)->'changes') e
                   WHERE e->'payload'->>'full_name' = 'Own B') THEN RAISE EXCEPTION '4d B pushing as A is hidden from A'; END IF;

    -- 5. replay stays a replay (014) with the coerced device
    res := pg_temp.p1(r1, a1, 'waiters', 'insert', w3, jsonb_build_object('full_name', 'Forged', 'device_id', a2, 'updated_at', '2026-12-08 08:00:00'));
    IF res->>'code' <> 'already_applied' THEN RAISE EXCEPTION '5 replay: %', res; END IF;

    -- 6. catalog audit: every function that reads change_log or devices mentions restaurant_id
    SELECT string_agg(p.proname, ', ') INTO bad
    FROM pg_proc p JOIN pg_namespace ns ON ns.oid = p.pronamespace
    WHERE ns.nspname = 'public' AND p.prosrc ~ '(change_log|devices)' AND p.prosrc !~ 'restaurant_id';
    IF bad IS NOT NULL THEN RAISE EXCEPTION '6 functions touching change_log/devices without restaurant_id: %', bad; END IF;
END $$;

SET LOCAL ROLE natra_app;
DO $$
DECLARE s text; refused int := 0;
    stmts text[] := ARRAY[
        'SELECT push_row_restaurant(''waiters'', gen_random_uuid())',
        'SELECT push_effective_device(gen_random_uuid(), gen_random_uuid(), ''{}''::jsonb)'];
BEGIN
    FOREACH s IN ARRAY stmts LOOP
        BEGIN EXECUTE s; RAISE EXCEPTION 'natra_app was allowed: %', s;
        EXCEPTION WHEN insufficient_privilege THEN refused := refused + 1; END;
    END LOOP;
    IF refused <> 2 THEN RAISE EXCEPTION 'only % refused', refused; END IF;
END $$;
RESET ROLE;

DO $$ BEGIN
    IF schema_version() < 17 THEN RAISE EXCEPTION 'schema_version() < 17'; END IF;
    RAISE NOTICE '017_tenant_restrict_test: all checks passed';
END $$;
ROLLBACK;
