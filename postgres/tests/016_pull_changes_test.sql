-- Test for postgres/016_pull_changes.sql (P2-16). Owner/superuser, after 001-016. Rolled back.
-- Run: psql -v ON_ERROR_STOP=1 -f postgres/tests/016_pull_changes_test.sql
BEGIN;
DO $$
DECLARE
    r  constant text := '11111111-1111-4111-8111-111111111111';
    r2 constant text := '22222222-2222-4222-8222-222222222222';
    da constant text := 'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa';
    db constant text := 'bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb';
    dc constant text := 'cccccccc-cccc-4ccc-8ccc-cccccccccccc';
    dz constant text := 'dddddddd-dddd-4ddd-8ddd-dddddddddddd';
    c  constant text := 'c1000000-0000-4000-8000-000000000001';
    w1 constant text := '00000000-0000-4000-8000-000000000001';
    w2 constant text := '00000000-0000-4000-8000-000000000002';
    i1 constant text := '11000000-0000-4000-8000-000000000001';
    res jsonb; cur bigint; pages int; got jsonb; n int; seqs bigint[]; head bigint;
BEGIN
    -- Data: device A pushes category, waiter, item (3 rows); device B pushes a waiter (1 row); A one more update.
    PERFORM push_changes(jsonb_build_object('restaurant_id', r, 'device_id', da, 'entries', jsonb_build_array(
        jsonb_build_object('table_name', 'categories', 'operation', 'insert', 'record_id', c,
            'payload', jsonb_build_object('id', c, 'name', 'Drinks', 'updated_at', '2026-12-08 08:00:00')),
        jsonb_build_object('table_name', 'waiters', 'operation', 'insert', 'record_id', w1,
            'payload', jsonb_build_object('id', w1, 'full_name', 'Abel', 'updated_at', '2026-12-08 08:00:00')),
        jsonb_build_object('table_name', 'items', 'operation', 'insert', 'record_id', i1,
            'payload', jsonb_build_object('id', i1, 'category_id', c, 'name', 'Cola', 'type', 'ready_made',
                'purchase_cost', 1, 'selling_price', 2, 'updated_at', '2026-12-08 08:00:00')))));
    PERFORM push_changes(jsonb_build_object('restaurant_id', r, 'device_id', db, 'entries', jsonb_build_array(
        jsonb_build_object('table_name', 'waiters', 'operation', 'insert', 'record_id', w2,
            'payload', jsonb_build_object('id', w2, 'full_name', 'Bela', 'updated_at', '2026-12-08 09:00:00')))));
    PERFORM push_changes(jsonb_build_object('restaurant_id', r, 'device_id', da, 'entries', jsonb_build_array(
        jsonb_build_object('table_name', 'waiters', 'operation', 'update', 'record_id', w1,
            'payload', jsonb_build_object('id', w1, 'full_name', 'Abel 2', 'updated_at', '2026-12-08 10:00:00')))));
    SELECT max(seq) INTO head FROM change_log WHERE restaurant_id = r::uuid;

    -- 1. a brand-new device (never pushed) pulls everything, in seq order; it gets registered
    res := pull_changes(r::uuid, dc::uuid, 0);
    IF NOT (res->>'ok')::boolean OR (res->>'count')::int <> 5 OR (res->>'has_more')::boolean
       OR (res->>'next_cursor')::bigint <> head OR (res->>'latest_seq')::bigint <> head THEN RAISE EXCEPTION '1 full pull: %', res; END IF;
    SELECT array_agg((e->>'seq')::bigint ORDER BY ord) INTO seqs FROM jsonb_array_elements(res->'changes') WITH ORDINALITY x(e, ord);
    FOR n IN 2..5 LOOP IF seqs[n] <= seqs[n-1] THEN RAISE EXCEPTION '1 not in seq order'; END IF; END LOOP;
    IF res->'changes'->0->>'table_name' <> 'categories' OR res->'changes'->0->'payload'->>'name' <> 'Drinks'
       OR res->'changes'->4->'payload'->>'full_name' <> 'Abel 2' OR res->'changes'->0->>'op' <> 'insert' THEN
        RAISE EXCEPTION '1 content: %', res->'changes'; END IF;
    IF NOT EXISTS (SELECT 1 FROM devices WHERE id = dc::uuid AND restaurant_id = r::uuid) THEN RAISE EXCEPTION '1 device not registered'; END IF;

    -- 2. since = head -> nothing, has_more false, cursor stays
    res := pull_changes(r::uuid, dc::uuid, head);
    IF (res->>'count')::int <> 0 OR (res->>'has_more')::boolean OR (res->>'next_cursor')::bigint <> head THEN RAISE EXCEPTION '2 empty pull: %', res; END IF;

    -- 3. paging with limit 2: 2 + 2 + 1, cursor follows, union = everything, no duplicates
    cur := 0; pages := 0; got := '[]'::jsonb;
    LOOP
        res := pull_changes(r::uuid, dc::uuid, cur, 2);
        pages := pages + 1;
        got := got || (res->'changes');
        EXIT WHEN NOT (res->>'has_more')::boolean;
        IF (res->>'next_cursor')::bigint <= cur THEN RAISE EXCEPTION '3 cursor did not advance'; END IF;
        cur := (res->>'next_cursor')::bigint;
        IF pages > 10 THEN RAISE EXCEPTION '3 too many pages'; END IF;
    END LOOP;
    IF pages <> 3 OR jsonb_array_length(got) <> 5 THEN RAISE EXCEPTION '3 paging: % pages, % rows', pages, jsonb_array_length(got); END IF;
    IF (SELECT count(DISTINCT e->>'seq') FROM jsonb_array_elements(got) e) <> 5 THEN RAISE EXCEPTION '3 duplicates'; END IF;

    -- 4. own changes are skipped by default but the cursor still moves past them
    res := pull_changes(r::uuid, da::uuid, 0);                    -- A pushed 4 of the 5 rows; only B's is foreign
    IF (res->>'count')::int <> 1 OR res->'changes'->0->'payload'->>'full_name' <> 'Bela' OR (res->>'next_cursor')::bigint <> head THEN
        RAISE EXCEPTION '4 skip own: %', res; END IF;
    res := pull_changes(r::uuid, da::uuid, 0, 1);                 -- first scanned row is A's own: empty page, has_more true
    IF (res->>'count')::int <> 0 OR NOT (res->>'has_more')::boolean OR (res->>'next_cursor')::bigint <= 0 THEN
        RAISE EXCEPTION '4b empty page with more: %', res; END IF;
    res := pull_changes(r::uuid, da::uuid, 0, 500, true);          -- include_own
    IF (res->>'count')::int <> 5 THEN RAISE EXCEPTION '4c include own: %', res; END IF;

    -- 5. last_cursor records the highest since that was sent, never goes back
    PERFORM pull_changes(r::uuid, dc::uuid, head);
    PERFORM pull_changes(r::uuid, dc::uuid, 1);
    IF (SELECT last_cursor FROM devices WHERE id = dc::uuid) <> head THEN RAISE EXCEPTION '5 last_cursor'; END IF;

    -- 6. argument errors and unknown/foreign ids change nothing
    IF pull_changes(NULL, dc::uuid, 0)->>'error' <> 'invalid_restaurant_id' THEN RAISE EXCEPTION '6a'; END IF;
    IF pull_changes(r::uuid, NULL, 0)->>'error' <> 'invalid_device_id' THEN RAISE EXCEPTION '6b'; END IF;
    IF pull_changes(r::uuid, dc::uuid, -1)->>'error' <> 'invalid_since' THEN RAISE EXCEPTION '6c'; END IF;
    IF pull_changes(r::uuid, dc::uuid, NULL)->>'error' <> 'invalid_since' THEN RAISE EXCEPTION '6d'; END IF;
    IF pull_changes(r::uuid, dc::uuid, 0, 0)->>'error' <> 'invalid_limit' THEN RAISE EXCEPTION '6e'; END IF;
    IF pull_changes(r::uuid, dc::uuid, 0, 1001)->>'error' <> 'invalid_limit' THEN RAISE EXCEPTION '6f'; END IF;
    IF pull_changes(r::uuid, dc::uuid, 0, NULL)->>'error' <> 'invalid_limit' THEN RAISE EXCEPTION '6g'; END IF;
    IF pull_changes(r2::uuid, dz::uuid, 0)->>'error' <> 'unknown_restaurant' THEN RAISE EXCEPTION '6h'; END IF;
    IF EXISTS (SELECT 1 FROM devices WHERE id = dz::uuid) THEN RAISE EXCEPTION '6h registered a device'; END IF;

    -- 7. restaurant 2 (exists, device of its own) sees nothing of restaurant 1; a device of 1 cannot pull as 2
    PERFORM push_changes(jsonb_build_object('restaurant_id', r2, 'device_id', dz, 'entries', '[]'::jsonb));
    res := pull_changes(r2::uuid, dz::uuid, 0);
    IF (res->>'count')::int <> 0 OR (res->>'latest_seq')::bigint <> 0 THEN RAISE EXCEPTION '7a restaurant 2 sees data: %', res; END IF;
    IF pull_changes(r2::uuid, da::uuid, 0)->>'error' <> 'device_belongs_to_other_restaurant' THEN RAISE EXCEPTION '7b'; END IF;
END $$;

SET LOCAL ROLE natra_app;
DO $$ BEGIN
    IF NOT (pull_changes('11111111-1111-4111-8111-111111111111'::uuid, 'cccccccc-cccc-4ccc-8ccc-cccccccccccc'::uuid, 0)->>'ok')::boolean THEN
        RAISE EXCEPTION 'natra_app cannot call pull_changes'; END IF;
    BEGIN PERFORM 1 FROM change_log; RAISE EXCEPTION 'natra_app can read change_log';
    EXCEPTION WHEN insufficient_privilege THEN NULL; END;
END $$;
RESET ROLE;

DO $$ BEGIN
    IF schema_version() < 16 THEN RAISE EXCEPTION 'schema_version() < 16'; END IF;
    RAISE NOTICE '016_pull_changes_test: all checks passed';
END $$;
ROLLBACK;
