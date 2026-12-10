-- Test for postgres/026_change_log_retention.sql (P5-10). Owner/superuser, after 001-026, from the repo root
-- (it re-runs 010). Rolled back; leaves nothing.
-- Run: psql -v ON_ERROR_STOP=1 -f postgres/tests/026_change_log_retention_test.sql
-- Not executed in the chat that wrote it (no PostgreSQL there): expectations were worked out by hand from the SQL,
-- so if a check fails compare the group number with the file first.
BEGIN;
DO $$
DECLARE
    r  constant text := '11111111-1111-4111-8111-111111111111';
    r2 constant text := '22222222-2222-4222-8222-222222222222';
    da constant text := 'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa';
    db constant text := 'bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb';
    dc constant text := 'cccccccc-cccc-4ccc-8ccc-cccccccccccc';
    dz constant text := 'dddddddd-dddd-4ddd-8ddd-dddddddddddd';
    dy constant text := 'eeeeeeee-eeee-4eee-8eee-eeeeeeeeeeee';
    w1 constant text := '00000000-0000-4000-8000-000000000001';
    w2 constant text := '00000000-0000-4000-8000-000000000002';
    w3 constant text := '00000000-0000-4000-8000-000000000003';
    w9 constant text := '00000000-0000-4000-8000-000000000009';
    res jsonb; head bigint; early bigint; x_seq bigint; n int; got jsonb;
BEGIN
    -- Data for restaurant r (device A pushes everything):
    --   w1: insert + 3 updates (4 rows)   w2: insert (1 row)   w3: insert + soft delete (2 rows)   = 7 rows
    PERFORM push_changes(jsonb_build_object('restaurant_id', r, 'device_id', da, 'entries', jsonb_build_array(
        jsonb_build_object('table_name','waiters','operation','insert','record_id',w1,'payload',jsonb_build_object('id',w1,'full_name','Abel 1','updated_at','2026-11-01 08:00:00')),
        jsonb_build_object('table_name','waiters','operation','insert','record_id',w2,'payload',jsonb_build_object('id',w2,'full_name','Bela','updated_at','2026-11-01 08:00:00')),
        jsonb_build_object('table_name','waiters','operation','insert','record_id',w3,'payload',jsonb_build_object('id',w3,'full_name','Chaltu','updated_at','2026-11-01 08:00:00')))));
    SELECT max(seq) INTO early FROM change_log WHERE restaurant_id = r::uuid;      -- after the 3 inserts
    PERFORM push_changes(jsonb_build_object('restaurant_id', r, 'device_id', da, 'entries', jsonb_build_array(
        jsonb_build_object('table_name','waiters','operation','update','record_id',w1,'payload',jsonb_build_object('id',w1,'full_name','Abel 2','updated_at','2026-11-02 08:00:00')),
        jsonb_build_object('table_name','waiters','operation','update','record_id',w1,'payload',jsonb_build_object('id',w1,'full_name','Abel 3','updated_at','2026-11-03 08:00:00')),
        jsonb_build_object('table_name','waiters','operation','update','record_id',w1,'payload',jsonb_build_object('id',w1,'full_name','Abel 4','updated_at','2026-11-04 08:00:00')),
        jsonb_build_object('table_name','waiters','operation','delete','record_id',w3,'payload',jsonb_build_object('id',w3,'full_name','Chaltu','deleted_at','2026-11-02 09:00:00','updated_at','2026-11-02 09:00:00')))));
    SELECT max(seq) INTO head FROM change_log WHERE restaurant_id = r::uuid;
    IF (SELECT count(*) FROM change_log WHERE restaurant_id = r::uuid) <> 7 THEN RAISE EXCEPTION '0 setup: expected 7 log rows'; END IF;

    -- Device B joins and has pulled NOTHING yet (cursor 0); device A has pulled everything.
    PERFORM pull_changes(r::uuid, db::uuid, 0, 1);                        -- registers B, last_cursor 0
    PERFORM pull_changes(r::uuid, da::uuid, head);                        -- A at head
    -- Make every log row old (40 days).
    UPDATE change_log SET created_at = now() - interval '40 days' WHERE restaurant_id = r::uuid;

    -- 1. argument and identity errors change nothing
    IF compact_change_log(NULL, da::uuid)->>'error' <> 'invalid_restaurant_id' THEN RAISE EXCEPTION '1a'; END IF;
    IF compact_change_log(r::uuid, NULL)->>'error' <> 'invalid_device_id' THEN RAISE EXCEPTION '1b'; END IF;
    IF compact_change_log(r::uuid, da::uuid, 0)->>'error' <> 'invalid_keep_days' THEN RAISE EXCEPTION '1c'; END IF;
    IF compact_change_log(r::uuid, da::uuid, 3651)->>'error' <> 'invalid_keep_days' THEN RAISE EXCEPTION '1d'; END IF;
    IF compact_change_log(r::uuid, da::uuid, NULL)->>'error' <> 'invalid_keep_days' THEN RAISE EXCEPTION '1e'; END IF;
    IF compact_change_log(r::uuid, da::uuid, 30, 0)->>'error' <> 'invalid_max_rows' THEN RAISE EXCEPTION '1f'; END IF;
    IF compact_change_log(r::uuid, da::uuid, 30, 100001)->>'error' <> 'invalid_max_rows' THEN RAISE EXCEPTION '1g'; END IF;
    IF compact_change_log(r2::uuid, da::uuid)->>'error' <> 'unknown_restaurant' THEN RAISE EXCEPTION '1h'; END IF;
    IF compact_change_log(r::uuid, dz::uuid)->>'error' <> 'unknown_device' THEN RAISE EXCEPTION '1i'; END IF;
    IF EXISTS (SELECT 1 FROM devices WHERE id = dz::uuid) THEN RAISE EXCEPTION '1i registered a device'; END IF;
    IF (SELECT count(*) FROM change_log WHERE restaurant_id = r::uuid) <> 7 THEN RAISE EXCEPTION '1 errors deleted rows'; END IF;

    -- 2. a device that has not pulled anything (cursor 0, seen recently) holds the cutoff at 0: nothing deleted
    res := compact_change_log(r::uuid, da::uuid);
    IF NOT (res->>'ok')::boolean OR (res->>'cutoff_seq')::bigint <> 0 OR (res->>'deleted')::int <> 0
       OR (res->>'rows_left')::int <> 7 OR (res->>'has_more')::boolean THEN RAISE EXCEPTION '2 B holds the log back: %', res; END IF;

    -- 3. B pulls everything. Cutoff = head. Superseded rows: w1 x3 and w3 x1 = 4; w2 and the newest of w1/w3 stay.
    PERFORM pull_changes(r::uuid, db::uuid, head);
    -- 3a. keep_days larger than the age (40 days) protects everything
    res := compact_change_log(r::uuid, da::uuid, 60);
    IF (res->>'deleted')::int <> 0 OR (res->>'cutoff_seq')::bigint <> head THEN RAISE EXCEPTION '3a keep_days: %', res; END IF;
    -- 3b. max_rows 1 deletes one row and says there is more
    res := compact_change_log(r::uuid, da::uuid, 30, 1);
    IF (res->>'deleted')::int <> 1 OR NOT (res->>'has_more')::boolean THEN RAISE EXCEPTION '3b max_rows: %', res; END IF;
    -- 3c. the rest
    res := compact_change_log(r::uuid, da::uuid, 30);
    IF (res->>'deleted')::int <> 3 OR (res->>'has_more')::boolean OR (res->>'rows_left')::int <> 3 THEN RAISE EXCEPTION '3c rest: %', res; END IF;

    -- 4. what is left is the NEWEST row of every record, tombstone included
    IF (SELECT count(*) FROM change_log WHERE restaurant_id = r::uuid) <> 3 THEN RAISE EXCEPTION '4 rows left'; END IF;
    IF (SELECT payload->>'full_name' FROM change_log WHERE restaurant_id = r::uuid AND record_id = w1) <> 'Abel 4' THEN RAISE EXCEPTION '4 w1 newest'; END IF;
    IF (SELECT op FROM change_log WHERE restaurant_id = r::uuid AND record_id = w3) <> 'delete' THEN RAISE EXCEPTION '4 w3 tombstone'; END IF;
    IF (SELECT count(*) FROM change_log WHERE restaurant_id = r::uuid AND record_id = w2) <> 1 THEN RAISE EXCEPTION '4 w2'; END IF;

    -- 5. a second run changes nothing
    res := compact_change_log(r::uuid, da::uuid);
    IF (res->>'deleted')::int <> 0 OR (res->>'rows_left')::int <> 3 THEN RAISE EXCEPTION '5 idempotent: %', res; END IF;

    -- 6. a NEW device pulling from 0 still gets the complete current state (3 records, newest versions)
    res := pull_changes(r::uuid, dc::uuid, 0);
    IF (res->>'count')::int <> 3 THEN RAISE EXCEPTION '6 new device count: %', res; END IF;
    IF NOT EXISTS (SELECT 1 FROM jsonb_array_elements(res->'changes') e WHERE e->>'record_id' = w1 AND e->'payload'->>'full_name' = 'Abel 4')
       OR NOT EXISTS (SELECT 1 FROM jsonb_array_elements(res->'changes') e WHERE e->>'record_id' = w3 AND e->>'op' = 'delete')
       OR NOT EXISTS (SELECT 1 FROM jsonb_array_elements(res->'changes') e WHERE e->>'record_id' = w2) THEN
        RAISE EXCEPTION '6 new device content: %', res->'changes'; END IF;

    -- 7. an OLD cursor (before the updates) still ends with the newest version of what changed after it
    res := pull_changes(r::uuid, dc::uuid, early);
    IF NOT EXISTS (SELECT 1 FROM jsonb_array_elements(res->'changes') e WHERE e->>'record_id' = w1 AND e->'payload'->>'full_name' = 'Abel 4')
       OR NOT EXISTS (SELECT 1 FROM jsonb_array_elements(res->'changes') e WHERE e->>'record_id' = w3 AND e->>'op' = 'delete') THEN
        RAISE EXCEPTION '7 old cursor: %', res->'changes'; END IF;
    IF (SELECT count(*) FROM jsonb_array_elements(res->'changes') e WHERE e->>'record_id' = w1) <> 1 THEN RAISE EXCEPTION '7 w1 once'; END IF;

    -- 8. a RECENT superseded row is kept (keep_days), the old superseded one goes
    PERFORM push_changes(jsonb_build_object('restaurant_id', r, 'device_id', da, 'entries', jsonb_build_array(
        jsonb_build_object('table_name','waiters','operation','update','record_id',w2,'payload',jsonb_build_object('id',w2,'full_name','Bela 2','updated_at','2026-11-05 08:00:00')),
        jsonb_build_object('table_name','waiters','operation','update','record_id',w2,'payload',jsonb_build_object('id',w2,'full_name','Bela 3','updated_at','2026-11-06 08:00:00')))));
    SELECT max(seq) INTO head FROM change_log WHERE restaurant_id = r::uuid;
    SELECT min(seq) INTO x_seq FROM change_log WHERE restaurant_id = r::uuid AND payload->>'full_name' = 'Bela 2';
    PERFORM pull_changes(r::uuid, da::uuid, head);
    PERFORM pull_changes(r::uuid, db::uuid, head);
    PERFORM pull_changes(r::uuid, dc::uuid, head);
    res := compact_change_log(r::uuid, da::uuid);                         -- only the OLD w2 insert qualifies
    IF (res->>'deleted')::int <> 1 THEN RAISE EXCEPTION '8 deleted: %', res; END IF;
    IF NOT EXISTS (SELECT 1 FROM change_log WHERE seq = x_seq) THEN RAISE EXCEPTION '8 recent superseded row was deleted'; END IF;
    IF (SELECT count(*) FROM change_log WHERE restaurant_id = r::uuid AND record_id = w2) <> 2 THEN RAISE EXCEPTION '8 w2 rows'; END IF;

    -- 9. restaurant 2: a dormant device (not seen for 90 days, cursor 0) does NOT hold the log back
    PERFORM push_changes(jsonb_build_object('restaurant_id', r2, 'device_id', dy, 'entries', jsonb_build_array(
        jsonb_build_object('table_name','waiters','operation','insert','record_id',w9,'payload',jsonb_build_object('id',w9,'full_name','Zed 1','updated_at','2026-11-01 08:00:00')),
        jsonb_build_object('table_name','waiters','operation','update','record_id',w9,'payload',jsonb_build_object('id',w9,'full_name','Zed 2','updated_at','2026-11-02 08:00:00')))));
    SELECT max(seq) INTO head FROM change_log WHERE restaurant_id = r2::uuid;
    PERFORM pull_changes(r2::uuid, dz::uuid, 0, 1);                       -- dz registered, cursor 0
    PERFORM pull_changes(r2::uuid, dy::uuid, head);
    UPDATE change_log SET created_at = now() - interval '40 days' WHERE restaurant_id = r2::uuid;
    -- dz is recent with cursor 0 -> nothing
    res := compact_change_log(r2::uuid, dy::uuid);
    IF (res->>'deleted')::int <> 0 OR (res->>'cutoff_seq')::bigint <> 0 THEN RAISE EXCEPTION '9a recent slow device: %', res; END IF;
    -- dz not seen for 90 days -> ignored
    UPDATE devices SET last_seen_at = now() - interval '90 days' WHERE id = dz::uuid;
    res := compact_change_log(r2::uuid, dy::uuid);
    IF (res->>'deleted')::int <> 1 OR (res->>'cutoff_seq')::bigint <> head THEN RAISE EXCEPTION '9b dormant device: %', res; END IF;
    -- and a dormant device that comes back from cursor 0 still gets the newest state
    res := pull_changes(r2::uuid, dz::uuid, 0);
    IF (res->>'count')::int <> 1 OR res->'changes'->0->'payload'->>'full_name' <> 'Zed 2' THEN RAISE EXCEPTION '9c dormant returns: %', res; END IF;

    -- 10. tenancy: a device of restaurant 1 cannot compact restaurant 2, and restaurant 1's run never touched restaurant 2
    IF compact_change_log(r2::uuid, da::uuid)->>'error' <> 'device_belongs_to_other_restaurant' THEN RAISE EXCEPTION '10a'; END IF;
    IF (SELECT count(*) FROM change_log WHERE restaurant_id = r2::uuid) <> 1 THEN RAISE EXCEPTION '10b restaurant 2 rows'; END IF;
END $$;

-- 11. rights: natra_app can call it, cannot read change_log
\i postgres/010_grants.sql
SET LOCAL ROLE natra_app;
DO $$
DECLARE res jsonb;
BEGIN
    res := compact_change_log('11111111-1111-4111-8111-111111111111'::uuid, 'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa'::uuid);
    IF NOT (res->>'ok')::boolean THEN RAISE EXCEPTION '11 natra_app cannot call compact_change_log: %', res; END IF;
    BEGIN PERFORM 1 FROM change_log; RAISE EXCEPTION '11 natra_app can read change_log';
    EXCEPTION WHEN insufficient_privilege THEN NULL; END;
    BEGIN DELETE FROM change_log; RAISE EXCEPTION '11 natra_app can delete from change_log';
    EXCEPTION WHEN insufficient_privilege THEN NULL; END;
END $$;
RESET ROLE;

-- 12. PUBLIC has no right to run it
DO $$ BEGIN
    IF has_function_privilege('public', 'compact_change_log(uuid, uuid, int, int)', 'EXECUTE') THEN
        RAISE EXCEPTION '12 PUBLIC can run compact_change_log'; END IF;
    IF schema_version() < 26 THEN RAISE EXCEPTION 'schema_version() < 26'; END IF;
    RAISE NOTICE '026_change_log_retention_test: all checks passed';
END $$;
ROLLBACK;
