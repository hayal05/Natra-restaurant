-- Test for postgres/014_push_idempotent.sql (P2-14). Run as the owner/superuser
-- after 001-014. Rolled back.
-- Run: psql -v ON_ERROR_STOP=1 -f postgres/tests/014_push_idempotent_test.sql
-- "Changes nothing" is proven with ctid: any UPDATE writes a new tuple version
-- (new ctid) even inside one transaction; an untouched row keeps its ctid.
BEGIN;

DO $$
DECLARE
    r  constant text := '11111111-1111-4111-8111-111111111111';
    da constant text := 'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa';
    w  constant text := '00000000-0000-4000-8000-000000000001';
    c  constant text := 'c1000000-0000-4000-8000-000000000001';
    i  constant text := '11000000-0000-4000-8000-000000000001';
    batch jsonb; res jsonb; res2 jsonb; n int;
    cw tid; cc tid; ci tid; rows_before bigint;
BEGIN
    batch := jsonb_build_object('restaurant_id', r, 'device_id', da, 'entries', jsonb_build_array(
        jsonb_build_object('queue_id', 1, 'table_name', 'waiters', 'operation', 'insert', 'record_id', w,
            'payload', jsonb_build_object('id', w, 'full_name', 'Abel', 'phone', NULL, 'profile_photo', NULL,
                'is_active', 1, 'created_at', '2026-12-08 08:00:00', 'updated_at', '2026-12-08 10:00:00', 'deleted_at', NULL)),
        jsonb_build_object('queue_id', 2, 'table_name', 'categories', 'operation', 'insert', 'record_id', c,
            'payload', jsonb_build_object('id', c, 'name', 'Drinks', 'description', NULL,
                'created_at', '2026-12-08 08:00:00', 'updated_at', '2026-12-08 08:00:00', 'deleted_at', NULL)),
        jsonb_build_object('queue_id', 3, 'table_name', 'items', 'operation', 'insert', 'record_id', i,
            'payload', jsonb_build_object('id', i, 'category_id', c, 'name', 'Cola', 'type', 'ready_made',
                'purchase_cost', 1500, 'selling_price', 1999, 'is_active', 1,
                'created_at', '2026-12-08 08:00:00', 'updated_at', '2026-12-08 08:00:00', 'deleted_at', NULL))));

    -- 1. first push applies all three
    res := push_changes(batch);
    IF (res->>'errors')::int <> 0 OR (SELECT count(*) FROM jsonb_array_elements(res->'results') e WHERE e->>'status' = 'applied') <> 3 THEN
        RAISE EXCEPTION '1 first push: %', res; END IF;
    SELECT ctid INTO cw FROM waiters WHERE id = w::uuid;
    SELECT ctid INTO cc FROM categories WHERE id = c::uuid;
    SELECT ctid INTO ci FROM items WHERE id = i::uuid;

    -- 2. the same batch again: all ignored/already_applied, no error, nothing rewritten
    res2 := push_changes(batch);
    IF NOT (res2->>'ok')::boolean OR (res2->>'errors')::int <> 0 THEN RAISE EXCEPTION '2 replay: %', res2; END IF;
    FOR n IN 0..2 LOOP
        IF res2->'results'->n->>'status' <> 'ignored' OR res2->'results'->n->>'code' <> 'already_applied' THEN
            RAISE EXCEPTION '2 replay entry %: %', n, res2->'results'->n; END IF;
        IF res2->'results'->n->>'queue_id' <> (n + 1)::text THEN RAISE EXCEPTION '2 queue_id echo'; END IF;
    END LOOP;
    IF (SELECT ctid FROM waiters WHERE id = w::uuid) <> cw OR (SELECT ctid FROM categories WHERE id = c::uuid) <> cc
       OR (SELECT ctid FROM items WHERE id = i::uuid) <> ci THEN RAISE EXCEPTION '2 replay rewrote a row'; END IF;

    -- 3. replay in another spelling (upper-case ids, operation update) is still a replay
    res := push_changes(jsonb_build_object('restaurant_id', r, 'device_id', da, 'entries', jsonb_build_array(
        jsonb_build_object('table_name', 'waiters', 'operation', 'update', 'record_id', upper(w),
            'payload', jsonb_build_object('full_name', 'Abel', 'is_active', true, 'updated_at', '2026-12-08T10:00:00Z',
                'created_at', '2026-12-08 08:00:00', 'id', w)))));
    IF res->'results'->0->>'code' <> 'already_applied' THEN RAISE EXCEPTION '3 other spelling: %', res; END IF;
    IF (SELECT ctid FROM waiters WHERE id = w::uuid) <> cw THEN RAISE EXCEPTION '3 rewrote the row'; END IF;

    -- 4. same timestamp, different content = NOT a replay (tie: the later entry wins)
    res := push_changes(jsonb_build_object('restaurant_id', r, 'device_id', da, 'entries', jsonb_build_array(
        jsonb_build_object('table_name', 'waiters', 'operation', 'update', 'record_id', w,
            'payload', jsonb_build_object('id', w, 'full_name', 'Abel Two', 'is_active', 1,
                'created_at', '2026-12-08 08:00:00', 'updated_at', '2026-12-08 10:00:00')))));
    IF res->'results'->0->>'status' <> 'applied' THEN RAISE EXCEPTION '4 tie with new content: %', res; END IF;
    IF (SELECT full_name FROM waiters WHERE id = w::uuid) <> 'Abel Two' THEN RAISE EXCEPTION '4 not applied'; END IF;
    -- and the old content, now replayed, is a tie again and wins again (deterministic: last arrival)
    res := push_changes(batch);
    IF res->'results'->0->>'status' <> 'applied' OR (SELECT full_name FROM waiters WHERE id = w::uuid) <> 'Abel' THEN
        RAISE EXCEPTION '4b tie again: %', res->'results'->0; END IF;

    -- 5. older entries keep their own code
    res := push_changes(jsonb_build_object('restaurant_id', r, 'device_id', da, 'entries', jsonb_build_array(
        jsonb_build_object('table_name', 'categories', 'operation', 'update', 'record_id', c,
            'payload', jsonb_build_object('id', c, 'name', 'Old', 'updated_at', '2026-12-08 07:00:00')))));
    IF res->'results'->0->>'code' <> 'older_than_server' THEN RAISE EXCEPTION '5 older: %', res; END IF;

    -- 6. one changed field is enough to count as new (price)
    res := push_changes(jsonb_build_object('restaurant_id', r, 'device_id', da, 'entries', jsonb_build_array(
        jsonb_build_object('table_name', 'items', 'operation', 'update', 'record_id', i,
            'payload', jsonb_build_object('id', i, 'category_id', c, 'name', 'Cola', 'type', 'ready_made',
                'purchase_cost', 1500, 'selling_price', 2000, 'is_active', 1,
                'created_at', '2026-12-08 08:00:00', 'updated_at', '2026-12-08 08:00:00')))));
    IF res->'results'->0->>'status' <> 'applied' OR (SELECT selling_price FROM items WHERE id = i::uuid) <> 2000 THEN
        RAISE EXCEPTION '6 changed price: %', res; END IF;

    -- 7. replays create no rows anywhere
    SELECT (SELECT count(*) FROM waiters) + (SELECT count(*) FROM categories) + (SELECT count(*) FROM items) INTO rows_before;
    PERFORM push_changes(batch); PERFORM push_changes(batch);
    IF (SELECT (SELECT count(*) FROM waiters) + (SELECT count(*) FROM categories) + (SELECT count(*) FROM items)) <> rows_before THEN
        RAISE EXCEPTION '7 replay added rows'; END IF;
END $$;

DO $$ BEGIN
    IF schema_version() < 14 THEN RAISE EXCEPTION 'schema_version() < 14'; END IF;
    RAISE NOTICE '014_push_idempotent_test: all checks passed';
END $$;
ROLLBACK;
