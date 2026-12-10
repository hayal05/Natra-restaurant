-- Test for postgres/013_push_apply_master.sql (P2-13). Run as the owner/superuser
-- after 001-013 or 001-014 (SET ROLE note as in the 009 test). Everything is rolled back.
-- Run: psql -v ON_ERROR_STOP=1 -f postgres/tests/013_push_apply_master_test.sql
BEGIN;

-- Test helper: push ONE entry as restaurant r from device d, return its result.
CREATE FUNCTION pg_temp.p1(r text, d text, tbl text, op text, id text, pl jsonb) RETURNS jsonb
LANGUAGE sql AS $$
    SELECT push_changes(jsonb_build_object('restaurant_id', r, 'device_id', d, 'entries',
        jsonb_build_array(jsonb_build_object('table_name', tbl, 'operation', op, 'record_id', id,
            'payload', jsonb_build_object('id', id) || pl))))->'results'->0
$$;

DO $$
DECLARE
    r   constant text := '11111111-1111-4111-8111-111111111111';
    r2  constant text := '22222222-2222-4222-8222-222222222222';
    da  constant text := 'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa';   -- device A (restaurant 1)
    db  constant text := 'bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb';   -- device B (restaurant 1)
    dc  constant text := 'cccccccc-cccc-4ccc-8ccc-cccccccccccc';   -- device C (restaurant 2)
    res jsonb; n int; s text;
    w   text; w2 text := '00000000-0000-4000-8000-000000000002'; w3 text := '00000000-0000-4000-8000-000000000003';
    w4  text := '00000000-0000-4000-8000-000000000004'; w5 text := '00000000-0000-4000-8000-000000000005';
    c1  text := 'c1000000-0000-4000-8000-000000000001'; c2 text := 'c1000000-0000-4000-8000-000000000002';
    c3  text := 'c1000000-0000-4000-8000-000000000003';
    i1  text := '11000000-0000-4000-8000-000000000001'; i2 text := '11000000-0000-4000-8000-000000000002';
    i3  text := '11000000-0000-4000-8000-000000000003'; i4 text := '11000000-0000-4000-8000-000000000004';
BEGIN
    w := '00000000-0000-4000-8000-000000000001';

    ------------------------------------------------------------------ 1. inserts
    res := pg_temp.p1(r, da, 'waiters', 'insert', w, jsonb_build_object(
        'full_name', 'Abel', 'phone', '0911', 'profile_photo', NULL, 'is_active', 1,
        'created_at', '2026-12-08 08:00:00', 'updated_at', '2026-12-08 10:00:00', 'deleted_at', NULL));
    IF res->>'status' <> 'applied' THEN RAISE EXCEPTION '1a waiter insert: %', res; END IF;
    IF NOT EXISTS (SELECT 1 FROM waiters WHERE id = w::uuid AND restaurant_id = r::uuid AND device_id = da::uuid
                   AND full_name = 'Abel' AND phone = '0911' AND is_active
                   AND updated_at = '2026-12-08 10:00:00+00'::timestamptz
                   AND created_at = '2026-12-08 08:00:00+00'::timestamptz AND deleted_at IS NULL) THEN
        RAISE EXCEPTION '1a waiter row wrong'; END IF;

    res := pg_temp.p1(r, da, 'categories', 'insert', c1, jsonb_build_object(
        'name', 'Drinks', 'description', 'Cold', 'created_at', '2026-12-08 08:00:00', 'updated_at', '2026-12-08 08:00:00'));
    IF res->>'status' <> 'applied' THEN RAISE EXCEPTION '1b category insert: %', res; END IF;

    res := pg_temp.p1(r, da, 'items', 'insert', i1, jsonb_build_object(
        'category_id', c1, 'name', 'Cola', 'type', 'ready_made', 'purchase_cost', 1500, 'selling_price', 1999,
        'is_active', 0, 'created_at', '2026-12-08 08:00:00', 'updated_at', '2026-12-08 08:00:00'));
    IF res->>'status' <> 'applied' THEN RAISE EXCEPTION '1c item insert: %', res; END IF;
    IF NOT EXISTS (SELECT 1 FROM items WHERE id = i1::uuid AND category_id = c1::uuid AND purchase_cost = 1500
                   AND selling_price = 1999 AND NOT is_active AND restaurant_id = r::uuid) THEN
        RAISE EXCEPTION '1c item row wrong'; END IF;

    -- cookable item: NULL purchase_cost, no category
    res := pg_temp.p1(r, da, 'items', 'insert', i2, jsonb_build_object(
        'category_id', NULL, 'name', 'Tibs', 'type', 'cookable', 'purchase_cost', NULL, 'selling_price', 25000,
        'updated_at', '2026-12-08 08:00:00'));
    IF res->>'status' <> 'applied' THEN RAISE EXCEPTION '1d cookable item: %', res; END IF;

    ------------------------------------------------------------------ 2. last write wins
    -- newer update applies
    res := pg_temp.p1(r, db, 'waiters', 'update', w, jsonb_build_object(
        'full_name', 'Abel B', 'is_active', 1, 'updated_at', '2026-12-08 11:00:00', 'device_id', db));
    IF res->>'status' <> 'applied' THEN RAISE EXCEPTION '2a newer update: %', res; END IF;
    -- an OLDER update arriving later is ignored and changes nothing
    res := pg_temp.p1(r, da, 'waiters', 'update', w, jsonb_build_object(
        'full_name', 'Abel OLD', 'is_active', 0, 'updated_at', '2026-12-08 09:00:00'));
    IF res->>'status' <> 'ignored' OR res->>'code' <> 'older_than_server' THEN RAISE EXCEPTION '2b older update: %', res; END IF;
    SELECT full_name INTO s FROM waiters WHERE id = w::uuid;
    IF s <> 'Abel B' THEN RAISE EXCEPTION '2b stale write changed the row: %', s; END IF;
    IF (SELECT device_id FROM waiters WHERE id = w::uuid) <> db::uuid THEN RAISE EXCEPTION '2b device stamp'; END IF;

    -- order independence: two devices, different timestamps, both orders -> same winner
    PERFORM pg_temp.p1(r, da, 'waiters', 'insert', w2, jsonb_build_object('full_name', 'A-late', 'updated_at', '2026-12-08 12:00:00'));
    PERFORM pg_temp.p1(r, db, 'waiters', 'update', w2, jsonb_build_object('full_name', 'B-early', 'updated_at', '2026-12-08 07:00:00'));
    PERFORM pg_temp.p1(r, db, 'waiters', 'insert', w3, jsonb_build_object('full_name', 'B-early', 'updated_at', '2026-12-08 07:00:00'));
    PERFORM pg_temp.p1(r, da, 'waiters', 'update', w3, jsonb_build_object('full_name', 'A-late', 'updated_at', '2026-12-08 12:00:00'));
    IF (SELECT full_name FROM waiters WHERE id = w2::uuid) <> 'A-late'
       OR (SELECT full_name FROM waiters WHERE id = w3::uuid) <> 'A-late' THEN
        RAISE EXCEPTION '2c result depends on arrival order'; END IF;

    -- identical timestamps: the entry that arrives later wins (and the same order always gives the same result)
    PERFORM pg_temp.p1(r, da, 'waiters', 'insert', w4, jsonb_build_object('full_name', 'first', 'updated_at', '2026-12-08 12:00:00'));
    res := pg_temp.p1(r, db, 'waiters', 'update', w4, jsonb_build_object('full_name', 'second', 'updated_at', '2026-12-08 12:00:00'));
    IF res->>'status' <> 'applied' THEN RAISE EXCEPTION '2d tie: %', res; END IF;
    IF (SELECT full_name FROM waiters WHERE id = w4::uuid) <> 'second' THEN RAISE EXCEPTION '2d tie: later entry must win'; END IF;
    PERFORM pg_temp.p1(r, da, 'waiters', 'update', w4, jsonb_build_object('full_name', 'third', 'updated_at', '2026-12-08 12:00:00'));
    IF (SELECT full_name FROM waiters WHERE id = w4::uuid) <> 'third' THEN RAISE EXCEPTION '2d tie, second round'; END IF;

    -- replaying the exact same entry changes nothing visible
    SELECT count(*) INTO n FROM waiters WHERE restaurant_id = r::uuid;
    PERFORM pg_temp.p1(r, da, 'waiters', 'update', w4, jsonb_build_object('full_name', 'third', 'updated_at', '2026-12-08 12:00:00'));
    IF (SELECT count(*) FROM waiters WHERE restaurant_id = r::uuid) <> n THEN RAISE EXCEPTION '2e replay added a row'; END IF;
    IF (SELECT full_name FROM waiters WHERE id = w4::uuid) <> 'third' THEN RAISE EXCEPTION '2e replay changed the row'; END IF;

    -- item last-write-wins too (price edited on two devices)
    PERFORM pg_temp.p1(r, db, 'items', 'update', i1, jsonb_build_object(
        'category_id', c1, 'name', 'Cola', 'type', 'ready_made', 'purchase_cost', 1500, 'selling_price', 2500,
        'is_active', 1, 'updated_at', '2026-12-08 13:00:00'));
    PERFORM pg_temp.p1(r, da, 'items', 'update', i1, jsonb_build_object(
        'category_id', c1, 'name', 'Cola', 'type', 'ready_made', 'purchase_cost', 1500, 'selling_price', 2100,
        'is_active', 1, 'updated_at', '2026-12-08 12:30:00'));
    IF (SELECT selling_price FROM items WHERE id = i1::uuid) <> 2500 THEN RAISE EXCEPTION '2f item LWW'; END IF;

    ------------------------------------------------------------------ 3. soft delete
    res := pg_temp.p1(r, da, 'waiters', 'update', w5, jsonb_build_object('full_name', 'Gone', 'updated_at', '2026-12-08 08:00:00'));
    res := pg_temp.p1(r, da, 'waiters', 'update', w5, jsonb_build_object(
        'full_name', 'Gone', 'updated_at', '2026-12-08 09:00:00', 'deleted_at', '2026-12-08 09:00:00'));
    IF res->>'status' <> 'applied' OR (SELECT deleted_at FROM waiters WHERE id = w5::uuid) IS NULL THEN
        RAISE EXCEPTION '3a soft delete via update: %', res; END IF;
    -- a "delete" entry marks deleted (never a physical delete) and needs deleted_at
    res := pg_temp.p1(r, da, 'items', 'delete', i2, jsonb_build_object(
        'category_id', NULL, 'name', 'Tibs', 'type', 'cookable', 'purchase_cost', NULL, 'selling_price', 25000,
        'updated_at', '2026-12-08 09:00:00', 'deleted_at', '2026-12-08 09:00:00'));
    IF res->>'status' <> 'applied' OR (SELECT deleted_at FROM items WHERE id = i2::uuid) IS NULL THEN
        RAISE EXCEPTION '3b delete entry: %', res; END IF;
    res := pg_temp.p1(r, da, 'items', 'delete', i2, jsonb_build_object(
        'category_id', NULL, 'name', 'Tibs', 'type', 'cookable', 'purchase_cost', NULL, 'selling_price', 25000,
        'updated_at', '2026-12-08 10:00:00', 'deleted_at', NULL));
    IF res->>'code' <> 'invalid_value' THEN RAISE EXCEPTION '3c delete without deleted_at: %', res; END IF;

    ------------------------------------------------------------------ 4. another restaurant
    res := pg_temp.p1(r2, dc, 'waiters', 'update', w, jsonb_build_object('full_name', 'Hijack', 'updated_at', '2030-01-01 00:00:00'));
    IF res->>'code' <> 'id_belongs_to_other_restaurant' THEN RAISE EXCEPTION '4a cross-restaurant id: %', res; END IF;
    IF (SELECT full_name FROM waiters WHERE id = w::uuid) <> 'Abel B' THEN RAISE EXCEPTION '4a row was changed'; END IF;
    -- restaurant 2 can have its own rows with its own ids; same category name is fine across restaurants
    res := pg_temp.p1(r2, dc, 'categories', 'insert', c3, jsonb_build_object('name', 'Drinks', 'updated_at', '2026-12-08 08:00:00'));
    IF res->>'status' <> 'applied' THEN RAISE EXCEPTION '4b same name other restaurant: %', res; END IF;
    -- an item may not point at another restaurant's category
    res := pg_temp.p1(r2, dc, 'items', 'insert', i3, jsonb_build_object(
        'category_id', c1, 'name', 'X', 'type', 'ready_made', 'purchase_cost', 1, 'selling_price', 2, 'updated_at', '2026-12-08 08:00:00'));
    IF res->>'code' <> 'unknown_category' THEN RAISE EXCEPTION '4c foreign category: %', res; END IF;

    ------------------------------------------------------------------ 5. errors stay per entry
    res := push_changes(jsonb_build_object('restaurant_id', r, 'device_id', da, 'entries', jsonb_build_array(
        -- 0: unknown category
        jsonb_build_object('table_name', 'items', 'operation', 'insert', 'record_id', i3, 'payload', jsonb_build_object(
            'id', i3, 'category_id', c2, 'name', 'Bad', 'type', 'ready_made', 'purchase_cost', 1, 'selling_price', 2, 'updated_at', '2026-12-08 08:00:00')),
        -- 1: good waiter
        jsonb_build_object('table_name', 'waiters', 'operation', 'insert', 'record_id', w5, 'payload', jsonb_build_object(
            'id', w5, 'full_name', 'Gone', 'updated_at', '2026-12-08 09:00:00', 'deleted_at', '2026-12-08 09:00:00')),
        -- 2: CHECK violation (cookable with a purchase cost)
        jsonb_build_object('table_name', 'items', 'operation', 'insert', 'record_id', i4, 'payload', jsonb_build_object(
            'id', i4, 'name', 'Bad2', 'type', 'cookable', 'purchase_cost', 5, 'selling_price', 2, 'updated_at', '2026-12-08 08:00:00')),
        -- 3: duplicate live category name in the same restaurant
        jsonb_build_object('table_name', 'categories', 'operation', 'insert', 'record_id', c2, 'payload', jsonb_build_object(
            'id', c2, 'name', 'Drinks', 'updated_at', '2026-12-08 08:30:00')),
        -- 4: fractional money
        jsonb_build_object('table_name', 'items', 'operation', 'insert', 'record_id', i4, 'payload', jsonb_build_object(
            'id', i4, 'name', 'Frac', 'type', 'ready_made', 'purchase_cost', 1, 'selling_price', 19.99, 'updated_at', '2026-12-08 08:00:00')),
        -- 5: missing updated_at
        jsonb_build_object('table_name', 'waiters', 'operation', 'insert', 'record_id', w3, 'payload', jsonb_build_object('id', w3, 'full_name', 'x')),
        -- 6: wrong type for a boolean
        jsonb_build_object('table_name', 'waiters', 'operation', 'insert', 'record_id', w3, 'payload', jsonb_build_object(
            'id', w3, 'full_name', 'x', 'is_active', 2, 'updated_at', '2026-12-08 14:00:00')),
        -- 7: bad time text
        jsonb_build_object('table_name', 'waiters', 'operation', 'insert', 'record_id', w3, 'payload', jsonb_build_object(
            'id', w3, 'full_name', 'x', 'updated_at', 'yesterday')),
        -- 8: missing NOT NULL (full_name)
        jsonb_build_object('table_name', 'waiters', 'operation', 'insert', 'record_id', w3, 'payload', jsonb_build_object(
            'id', w3, 'updated_at', '2026-12-08 14:00:00')),
        -- 9: a table not covered yet
        jsonb_build_object('table_name', 'raw_material_closing_audit', 'operation', 'insert', 'record_id', i4, 'payload', jsonb_build_object('id', i4)))));
    IF NOT (res->>'ok')::boolean OR (res->>'count')::int <> 10 THEN RAISE EXCEPTION '5 batch: %', res; END IF;
    IF res->'results'->0->>'code' <> 'unknown_category' THEN RAISE EXCEPTION '5.0: %', res->'results'->0; END IF;
    -- same data and same updated_at as stored: a tie, so it is applied (a no-op in effect)
    -- (013 alone: applied; with 014: ignored/already_applied. Both leave the row as it was.)
    IF res->'results'->1->>'status' NOT IN ('applied', 'ignored') THEN RAISE EXCEPTION '5.1 good entry among bad ones: %', res->'results'->1; END IF;
    IF res->'results'->2->>'code' <> 'invalid_value' THEN RAISE EXCEPTION '5.2 check violation: %', res->'results'->2; END IF;
    IF res->'results'->3->>'code' <> 'unique_conflict' THEN RAISE EXCEPTION '5.3 duplicate name: %', res->'results'->3; END IF;
    FOR n IN 4..8 LOOP
        IF res->'results'->n->>'code' <> 'invalid_value' THEN RAISE EXCEPTION '5.% should be invalid_value: %', n, res->'results'->n; END IF;
    END LOOP;
    IF res->'results'->9->>'code' <> 'not_implemented' THEN RAISE EXCEPTION '5.9: %', res->'results'->9; END IF;
    -- failed entries left nothing behind
    IF EXISTS (SELECT 1 FROM items WHERE id IN (i3::uuid, i4::uuid)) THEN RAISE EXCEPTION '5 failed item left a row'; END IF;
    IF EXISTS (SELECT 1 FROM categories WHERE id = c2::uuid) THEN RAISE EXCEPTION '5 failed category left a row'; END IF;
    IF (SELECT full_name FROM waiters WHERE id = w3::uuid) <> 'A-late' THEN RAISE EXCEPTION '5 failed waiter entries changed w3'; END IF;

    -- a deleted category name can be reused
    PERFORM pg_temp.p1(r, da, 'categories', 'update', c1, jsonb_build_object(
        'name', 'Drinks', 'updated_at', '2026-12-08 15:00:00', 'deleted_at', '2026-12-08 15:00:00'));
    res := pg_temp.p1(r, da, 'categories', 'insert', c2, jsonb_build_object('name', 'Drinks', 'updated_at', '2026-12-08 15:05:00'));
    IF res->>'status' <> 'applied' THEN RAISE EXCEPTION '5b reuse of a deleted name: %', res; END IF;

    -- nothing but the restaurant's own rows exist under restaurant 1 for these tables
    IF EXISTS (SELECT 1 FROM waiters WHERE id IN (w::uuid, w2::uuid, w3::uuid, w4::uuid, w5::uuid) AND restaurant_id <> r::uuid) THEN
        RAISE EXCEPTION 'a waiter has the wrong restaurant'; END IF;
    -- failed entries never reach change_log (empty before 015; after 015 only applied entries are logged)
    IF EXISTS (SELECT 1 FROM change_log WHERE record_id IN (i3, i4)) THEN RAISE EXCEPTION 'a failed item was logged'; END IF;
END $$;

-- natra_app still reaches only push_changes; not the new helpers.
SET LOCAL ROLE natra_app;
DO $$
DECLARE s text; refused int := 0;
    stmts text[] := ARRAY[
        'SELECT push_pl_text(''{}''::jsonb, ''x'')',
        'SELECT push_pl_ts(''{}''::jsonb, ''x'')',
        'SELECT push_apply_entry(gen_random_uuid(), gen_random_uuid(), ''{}''::jsonb)',
        'SELECT * FROM waiters',
        'INSERT INTO items (id) VALUES (gen_random_uuid())'];
BEGIN
    FOREACH s IN ARRAY stmts LOOP
        BEGIN EXECUTE s; RAISE EXCEPTION 'natra_app was allowed: %', s;
        EXCEPTION WHEN insufficient_privilege THEN refused := refused + 1; END;
    END LOOP;
    IF refused <> 5 THEN RAISE EXCEPTION 'only % refused', refused; END IF;
END $$;
RESET ROLE;

DO $$ BEGIN
    IF schema_version() < 13 THEN RAISE EXCEPTION 'schema_version() < 13'; END IF;
    RAISE NOTICE '013_push_apply_master_test: all checks passed';
END $$;
ROLLBACK;
