-- Test for the push/pull batch behaviour (P2-27): duplicates, out-of-order entries and large (5,000 row) batches.
-- Owner/superuser, after 001-025. Rolled back. Run: psql -v ON_ERROR_STOP=1 -f postgres/tests/027_batches_test.sql
-- Nothing here changes the server; it only calls push_changes / pull_changes like the real client.
--
-- WHAT IT CHECKS (all instants fixed on 2026-12-08, no closed month)
--   1. DUPLICATES   a replayed batch is `ignored/already_applied` entry by entry and writes nothing (no change_log row);
--                   the same record twice in ONE batch applies once; a TIE (same updated_at, other content) is applied
--                   (arrival order decides ties; only a strictly OLDER entry loses); a repeated delete applies once;
--                   `index` and `queue_id` are echoed per entry.
--   2. OUT OF ORDER the newest write wins whatever the arrival order (across batches and inside one batch); a delete that
--                   arrives first protects against an older insert; a child before its parent is refused for THAT entry only
--                   (`unknown_sale`, `unknown_category`, `unknown_material`), the rest of the batch is applied and the
--                   child can simply be pushed again afterwards.
--   3. LARGE        1,000 entries (the maximum) in one push; 1,001 are refused whole (`batch_too_large`, nothing written);
--                   5,000 new rows in 5 batches; the same 5,000 replayed; a second and third device pull all 5,000 with
--                   page sizes 1000 and 500 (every row once, in log order); 1,000 entries for ONE record in scrambled
--                   order (final row = newest, applied count = number of new highs in arrival order).
-- TIMING: every step prints `NOTICE: TIMING <label>: <n> entries in <ms> ms`; a summary is printed at the end. The test
-- asserts no time limit (hardware differs). Copy the summary into docs/PROGRESS.md.
BEGIN;
SET LOCAL TIME ZONE 'UTC';

CREATE TEMP TABLE timings (n serial PRIMARY KEY, label text, entries int, ms numeric) ON COMMIT DROP;
CREATE TEMP TABLE pulled  (n serial PRIMARY KEY, dev text, tbl text, record_id text) ON COMMIT DROP;

CREATE FUNCTION pg_temp.e(tbl text, op text, id text, pl jsonb) RETURNS jsonb LANGUAGE sql AS $$
    SELECT jsonb_build_object('table_name', tbl, 'operation', op, 'record_id', id, 'payload', jsonb_build_object('id', id) || pl)
$$;

CREATE FUNCTION pg_temp.n_status(res jsonb, s text) RETURNS int LANGUAGE sql AS $$
    SELECT count(*)::int FROM jsonb_array_elements(res->'results') x WHERE x->>'status' = s
$$;

CREATE FUNCTION pg_temp.n_code(res jsonb, s text, c text) RETURNS int LANGUAGE sql AS $$
    SELECT count(*)::int FROM jsonb_array_elements(res->'results') x WHERE x->>'status' = s AND x->>'code' = c
$$;

CREATE FUNCTION pg_temp.push(rid text, did text, entries jsonb) RETURNS jsonb LANGUAGE sql AS $$
    SELECT push_changes(jsonb_build_object('restaurant_id', rid, 'device_id', did, 'entries', entries))
$$;

-- number of change_log rows of a restaurant / of one record
CREATE FUNCTION pg_temp.logn(rid text) RETURNS int LANGUAGE sql AS $$
    SELECT count(*)::int FROM change_log WHERE restaurant_id = rid::uuid
$$;
CREATE FUNCTION pg_temp.logn_rec(rid text, id text) RETURNS int LANGUAGE sql AS $$
    SELECT count(*)::int FROM change_log WHERE restaurant_id = rid::uuid AND record_id = lower(id)
$$;

-- expense ids: e0000000-0000-4000-8000-<12 digits>; the digits sort like the numbers
CREATE FUNCTION pg_temp.eid(n int) RETURNS text LANGUAGE sql IMMUTABLE AS $$
    SELECT 'e0000000-0000-4000-8000-' || lpad(n::text, 12, '0')
$$;

CREATE FUNCTION pg_temp.mk_exp(id text, amount bigint, upd text) RETURNS jsonb LANGUAGE sql AS $$
    SELECT pg_temp.e('expenses', 'insert', id, jsonb_build_object('category', 'Bulk', 'amount', amount,
        'expense_date', '2026-12-08 08:00:00', 'created_at', '2026-12-08 00:00:00', 'updated_at', upd))
$$;

-- one push of the expenses eid(from_n) .. eid(to_n), amount 100 + n
CREATE FUNCTION pg_temp.push_range(rid text, did text, from_n int, to_n int, upd text) RETURNS jsonb LANGUAGE sql AS $$
    SELECT pg_temp.push(rid, did,
        (SELECT jsonb_agg(pg_temp.mk_exp(pg_temp.eid(g), 100 + g, upd) ORDER BY g) FROM generate_series(from_n, to_n) AS g))
$$;

CREATE FUNCTION pg_temp.note(lbl text, n int, t0 timestamptz) RETURNS void LANGUAGE plpgsql AS $$
DECLARE ms numeric := round(extract(epoch FROM clock_timestamp() - t0) * 1000, 1);
BEGIN
    INSERT INTO timings (label, entries, ms) VALUES (lbl, n, ms);
    RAISE NOTICE 'TIMING %: % entries in % ms', lbl, n, ms;
END $$;

-- reads every page (client rule: continue while has_more); rows go to `pulled` in the order received; returns the pages
CREATE FUNCTION pg_temp.pull_all(p_dev text, rid text, did text, lim int) RETURNS int LANGUAGE plpgsql AS $$
DECLARE cur bigint := 0; r jsonb; pages int := 0;
BEGIN
    LOOP
        r := pull_changes(rid::uuid, did::uuid, cur, lim, false);
        IF NOT (r->>'ok')::boolean THEN RAISE EXCEPTION 'pull refused: %', r; END IF;
        INSERT INTO pulled (dev, tbl, record_id)
        SELECT p_dev, c->>'table_name', c->>'record_id'
        FROM jsonb_array_elements(r->'changes') WITH ORDINALITY AS t(c, o) ORDER BY o;
        cur := (r->>'next_cursor')::bigint;
        pages := pages + 1;
        EXIT WHEN NOT (r->>'has_more')::boolean;
        IF pages > 100 THEN RAISE EXCEPTION 'pull does not end'; END IF;
    END LOOP;
    RETURN pages;
END $$;

DO $$
DECLARE
    r1  constant text := '27000000-0000-4000-8000-000000000001';   -- sections 1 and 2
    d1  constant text := '27a00000-0000-4000-8000-000000000001';
    r3  constant text := '27000000-0000-4000-8000-000000000003';   -- section 3
    d3  constant text := '27a00000-0000-4000-8000-000000000003';
    d3b constant text := '27a00000-0000-4000-8000-00000000003b';
    d3c constant text := '27a00000-0000-4000-8000-00000000003c';
    u1  constant text := 'c2700000-0000-4000-8000-000000000001';
    w1  constant text := '12700000-0000-4000-8000-000000000001';
    i1  constant text := '32700000-0000-4000-8000-000000000001';
    i2  constant text := '32700000-0000-4000-8000-000000000002';
    c2  constant text := '22700000-0000-4000-8000-000000000002';
    m1  constant text := '42700000-0000-4000-8000-000000000001';
    p1  constant text := '52700000-0000-4000-8000-000000000001';
    s1  constant text := '72700000-0000-4000-8000-000000000001';
    l1  constant text := '82700000-0000-4000-8000-000000000001';
    hh  constant text := '$2b$12$' || repeat('a', 53);
    res jsonb; n0 int; t0 timestamptz; pages int; b int; exp_applied int; entries jsonb; rec record;
    sec_start timestamptz := clock_timestamp();
BEGIN
    ---------------------------------------------------------------------------------------------------------------
    -- 1. DUPLICATES
    ---------------------------------------------------------------------------------------------------------------
    n0 := pg_temp.logn(r1);
    res := pg_temp.push(r1, d1, jsonb_build_array(
        pg_temp.mk_exp(pg_temp.eid(1), 101, '2026-12-08 09:00:00') || jsonb_build_object('queue_id', 501),
        pg_temp.mk_exp(pg_temp.eid(2), 102, '2026-12-08 09:00:00') || jsonb_build_object('queue_id', 502),
        pg_temp.mk_exp(pg_temp.eid(3), 103, '2026-12-08 09:00:00') || jsonb_build_object('queue_id', 503)));
    IF NOT (res->>'ok')::boolean OR pg_temp.n_status(res, 'applied') <> 3 THEN RAISE EXCEPTION '1a expected 3 applied: %', res; END IF;
    IF pg_temp.logn(r1) - n0 <> 3 THEN RAISE EXCEPTION '1a change_log should have 3 new rows'; END IF;
    -- every result says which entry it is about
    IF res->'results'->1->>'index' <> '1' OR res->'results'->1->>'queue_id' <> '502'
       OR res->'results'->1->>'table_name' <> 'expenses' OR res->'results'->1->>'record_id' <> pg_temp.eid(2) THEN
        RAISE EXCEPTION '1a index / queue_id / table_name / record_id not echoed: %', res->'results'->1;
    END IF;

    -- 1b. the same batch again (a retry after a lost answer): all replays, nothing written
    n0 := pg_temp.logn(r1);
    res := pg_temp.push(r1, d1, jsonb_build_array(
        pg_temp.mk_exp(pg_temp.eid(1), 101, '2026-12-08 09:00:00') || jsonb_build_object('queue_id', 501),
        pg_temp.mk_exp(pg_temp.eid(2), 102, '2026-12-08 09:00:00') || jsonb_build_object('queue_id', 502),
        pg_temp.mk_exp(pg_temp.eid(3), 103, '2026-12-08 09:00:00') || jsonb_build_object('queue_id', 503)));
    IF NOT (res->>'ok')::boolean OR pg_temp.n_code(res, 'ignored', 'already_applied') <> 3 OR (res->>'errors')::int <> 0 THEN
        RAISE EXCEPTION '1b expected 3 ignored/already_applied: %', res;
    END IF;
    IF pg_temp.logn(r1) <> n0 THEN RAISE EXCEPTION '1b a replay must not write change_log'; END IF;
    IF (SELECT count(*) FROM expenses WHERE restaurant_id = r1::uuid) <> 3 THEN RAISE EXCEPTION '1b expense count changed'; END IF;

    -- 1c. the same record twice inside ONE batch
    n0 := pg_temp.logn(r1);
    res := pg_temp.push(r1, d1, jsonb_build_array(
        pg_temp.mk_exp(pg_temp.eid(4), 104, '2026-12-08 09:00:00'),
        pg_temp.mk_exp(pg_temp.eid(4), 104, '2026-12-08 09:00:00')));
    IF res->'results'->0->>'status' <> 'applied' OR res->'results'->1->>'status' <> 'ignored' OR res->'results'->1->>'code' <> 'already_applied' THEN
        RAISE EXCEPTION '1c expected applied then ignored/already_applied: %', res->'results';
    END IF;
    IF pg_temp.logn(r1) - n0 <> 1 OR pg_temp.logn_rec(r1, pg_temp.eid(4)) <> 1 THEN RAISE EXCEPTION '1c the record must be logged once'; END IF;

    -- 1d. a TIE: same updated_at as the stored row but other content is applied (only a strictly older entry loses)
    res := pg_temp.push(r1, d1, jsonb_build_array(pg_temp.mk_exp(pg_temp.eid(1), 999, '2026-12-08 09:00:00')));
    IF res->'results'->0->>'status' <> 'applied' THEN RAISE EXCEPTION '1d a tie with other content must apply: %', res->'results'->0; END IF;
    IF (SELECT amount FROM expenses WHERE id = pg_temp.eid(1)::uuid) <> 999 THEN RAISE EXCEPTION '1d tie not stored'; END IF;
    IF pg_temp.logn_rec(r1, pg_temp.eid(1)) <> 2 THEN RAISE EXCEPTION '1d the tie must be logged (insert + tie)'; END IF;

    -- 1e. the same soft delete twice in one batch: applied once, the row stays (no hard delete)
    n0 := pg_temp.logn(r1);
    res := pg_temp.push(r1, d1, jsonb_build_array(
        pg_temp.e('expenses', 'delete', pg_temp.eid(2), jsonb_build_object('category', 'Bulk', 'amount', 102, 'expense_date', '2026-12-08 08:00:00',
            'created_at', '2026-12-08 00:00:00', 'updated_at', '2026-12-08 10:00:00', 'deleted_at', '2026-12-08 10:00:00')),
        pg_temp.e('expenses', 'delete', pg_temp.eid(2), jsonb_build_object('category', 'Bulk', 'amount', 102, 'expense_date', '2026-12-08 08:00:00',
            'created_at', '2026-12-08 00:00:00', 'updated_at', '2026-12-08 10:00:00', 'deleted_at', '2026-12-08 10:00:00'))));
    IF res->'results'->0->>'status' <> 'applied' OR res->'results'->1->>'code' <> 'already_applied' THEN
        RAISE EXCEPTION '1e expected applied then already_applied: %', res->'results';
    END IF;
    IF (SELECT deleted_at FROM expenses WHERE id = pg_temp.eid(2)::uuid) IS NULL THEN RAISE EXCEPTION '1e deleted_at not set'; END IF;
    IF pg_temp.logn(r1) - n0 <> 1 THEN RAISE EXCEPTION '1e the delete must be logged once'; END IF;

    RAISE NOTICE '027 section 1 (duplicates) ok';

    ---------------------------------------------------------------------------------------------------------------
    -- 2. OUT OF ORDER
    ---------------------------------------------------------------------------------------------------------------
    -- 2a. newest first across two pushes: the older arrival is ignored
    res := pg_temp.push(r1, d1, jsonb_build_array(pg_temp.mk_exp(pg_temp.eid(10), 300, '2026-12-08 12:00:00')));
    IF res->'results'->0->>'status' <> 'applied' THEN RAISE EXCEPTION '2a newest: %', res->'results'->0; END IF;
    res := pg_temp.push(r1, d1, jsonb_build_array(pg_temp.mk_exp(pg_temp.eid(10), 100, '2026-12-08 09:00:00')));
    IF res->'results'->0->>'status' <> 'ignored' OR res->'results'->0->>'code' <> 'older_than_server' THEN
        RAISE EXCEPTION '2a older arrival must be ignored/older_than_server: %', res->'results'->0;
    END IF;
    IF (SELECT amount FROM expenses WHERE id = pg_temp.eid(10)::uuid) <> 300 THEN RAISE EXCEPTION '2a the newest write was lost'; END IF;
    IF pg_temp.logn_rec(r1, pg_temp.eid(10)) <> 1 THEN RAISE EXCEPTION '2a an ignored entry must not be logged'; END IF;

    -- 2b. three versions in one batch, arrival 14:00, 13:00, 15:00
    res := pg_temp.push(r1, d1, jsonb_build_array(
        pg_temp.mk_exp(pg_temp.eid(11), 500, '2026-12-08 14:00:00'),
        pg_temp.mk_exp(pg_temp.eid(11), 400, '2026-12-08 13:00:00'),
        pg_temp.mk_exp(pg_temp.eid(11), 600, '2026-12-08 15:00:00')));
    IF res->'results'->0->>'status' <> 'applied' OR res->'results'->1->>'code' <> 'older_than_server' OR res->'results'->2->>'status' <> 'applied' THEN
        RAISE EXCEPTION '2b expected applied / older_than_server / applied: %', res->'results';
    END IF;
    IF (SELECT amount FROM expenses WHERE id = pg_temp.eid(11)::uuid) <> 600 THEN RAISE EXCEPTION '2b final amount is not the newest'; END IF;
    IF pg_temp.logn_rec(r1, pg_temp.eid(11)) <> 2 THEN RAISE EXCEPTION '2b expected 2 log rows (14:00 and 15:00)'; END IF;

    -- 2c. a delete arrives BEFORE the older insert: the tombstone wins, the old insert cannot bring the row back
    res := pg_temp.push(r1, d1, jsonb_build_array(
        pg_temp.e('expenses', 'delete', pg_temp.eid(12), jsonb_build_object('category', 'Bulk', 'amount', 120, 'expense_date', '2026-12-08 08:00:00',
            'created_at', '2026-12-08 00:00:00', 'updated_at', '2026-12-08 16:00:00', 'deleted_at', '2026-12-08 16:00:00'))));
    IF res->'results'->0->>'status' <> 'applied' THEN RAISE EXCEPTION '2c delete first: %', res->'results'->0; END IF;
    res := pg_temp.push(r1, d1, jsonb_build_array(pg_temp.mk_exp(pg_temp.eid(12), 120, '2026-12-08 15:00:00')));
    IF res->'results'->0->>'status' <> 'ignored' OR res->'results'->0->>'code' <> 'older_than_server' THEN
        RAISE EXCEPTION '2c older insert after a delete: %', res->'results'->0;
    END IF;
    IF (SELECT deleted_at FROM expenses WHERE id = pg_temp.eid(12)::uuid) IS NULL THEN RAISE EXCEPTION '2c the row came back'; END IF;

    -- parents used by the next checks: a user, a waiter and an item (no category)
    res := pg_temp.push(r1, d1, jsonb_build_array(
        pg_temp.e('users', 'insert', u1, jsonb_build_object('username', 'owner27', 'password_hash', hh, 'full_name', 'Owner', 'role', 'admin',
            'is_active', 1, 'created_at', '2026-12-08 07:00:00', 'updated_at', '2026-12-08 07:00:00')),
        pg_temp.e('waiters', 'insert', w1, jsonb_build_object('full_name', 'Abel', 'is_active', 1,
            'created_at', '2026-12-08 07:01:00', 'updated_at', '2026-12-08 07:01:00')),
        pg_temp.e('items', 'insert', i1, jsonb_build_object('name', 'Cola', 'type', 'ready_made', 'purchase_cost', 1000, 'selling_price', 2500,
            'is_active', 1, 'created_at', '2026-12-08 07:03:00', 'updated_at', '2026-12-08 07:03:00'))));
    IF pg_temp.n_status(res, 'applied') <> 3 THEN RAISE EXCEPTION '2 setup: %', res; END IF;

    -- 2d. a sale line arrives BEFORE its sale in the same batch: only the line is refused, the sale is applied
    n0 := pg_temp.logn(r1);
    res := pg_temp.push(r1, d1, jsonb_build_array(
        pg_temp.e('sale_items', 'insert', l1, jsonb_build_object('sale_id', s1, 'item_id', i1, 'item_name', 'Cola', 'item_type', 'ready_made',
            'quantity', 2, 'unit_price', 2500, 'unit_cost', 1000, 'line_total', 5000, 'line_cost', 2000,
            'created_at', '2026-12-08 10:00:00', 'updated_at', '2026-12-08 10:00:00')),
        pg_temp.e('sales', 'insert', s1, jsonb_build_object('waiter_id', w1, 'user_id', u1, 'total_quantity', 2, 'total_amount', 5000, 'total_cost', 2000,
            'total_profit', 3000, 'payment_method', 'cash', 'is_settled', 0, 'is_reversed', 0,
            'created_at', '2026-12-08 10:00:00', 'updated_at', '2026-12-08 10:00:00'))));
    IF NOT (res->>'ok')::boolean OR (res->>'errors')::int <> 1 THEN RAISE EXCEPTION '2d expected ok with 1 entry error: %', res; END IF;
    IF res->'results'->0->>'status' <> 'error' OR res->'results'->0->>'code' <> 'unknown_sale' THEN RAISE EXCEPTION '2d line: %', res->'results'->0; END IF;
    IF res->'results'->1->>'status' <> 'applied' THEN RAISE EXCEPTION '2d the sale must still be applied: %', res->'results'->1; END IF;
    IF pg_temp.logn(r1) - n0 <> 1 THEN RAISE EXCEPTION '2d only the sale is logged'; END IF;
    IF EXISTS (SELECT 1 FROM sale_items WHERE id = l1::uuid) THEN RAISE EXCEPTION '2d the refused line was written'; END IF;
    res := pg_temp.push(r1, d1, jsonb_build_array(
        pg_temp.e('sale_items', 'insert', l1, jsonb_build_object('sale_id', s1, 'item_id', i1, 'item_name', 'Cola', 'item_type', 'ready_made',
            'quantity', 2, 'unit_price', 2500, 'unit_cost', 1000, 'line_total', 5000, 'line_cost', 2000,
            'created_at', '2026-12-08 10:00:00', 'updated_at', '2026-12-08 10:00:00'))));
    IF res->'results'->0->>'status' <> 'applied' THEN RAISE EXCEPTION '2d the retried line must apply: %', res->'results'->0; END IF;

    -- 2e. an item arrives BEFORE its category
    n0 := pg_temp.logn(r1);
    res := pg_temp.push(r1, d1, jsonb_build_array(
        pg_temp.e('items', 'insert', i2, jsonb_build_object('name', 'Juice', 'type', 'ready_made', 'category_id', c2, 'purchase_cost', 500, 'selling_price', 1500,
            'is_active', 1, 'created_at', '2026-12-08 07:10:00', 'updated_at', '2026-12-08 07:10:00')),
        pg_temp.e('categories', 'insert', c2, jsonb_build_object('name', 'Juices27', 'created_at', '2026-12-08 07:09:00', 'updated_at', '2026-12-08 07:09:00'))));
    IF res->'results'->0->>'code' <> 'unknown_category' OR res->'results'->1->>'status' <> 'applied' THEN RAISE EXCEPTION '2e: %', res->'results'; END IF;
    IF pg_temp.logn(r1) - n0 <> 1 THEN RAISE EXCEPTION '2e only the category is logged'; END IF;
    res := pg_temp.push(r1, d1, jsonb_build_array(
        pg_temp.e('items', 'insert', i2, jsonb_build_object('name', 'Juice', 'type', 'ready_made', 'category_id', c2, 'purchase_cost', 500, 'selling_price', 1500,
            'is_active', 1, 'created_at', '2026-12-08 07:10:00', 'updated_at', '2026-12-08 07:10:00'))));
    IF res->'results'->0->>'status' <> 'applied' THEN RAISE EXCEPTION '2e the retried item must apply: %', res->'results'->0; END IF;

    -- 2f. a purchase arrives BEFORE its raw material
    res := pg_temp.push(r1, d1, jsonb_build_array(
        pg_temp.e('raw_material_purchases', 'insert', p1, jsonb_build_object('raw_material_id', m1, 'quantity', 2.5, 'unit_cost', 4000, 'total_cost', 10000,
            'purchase_date', '2026-12-08 07:30:00', 'created_at', '2026-12-08 07:30:00', 'updated_at', '2026-12-08 07:30:00')),
        pg_temp.e('raw_materials', 'insert', m1, jsonb_build_object('name', 'Flour27', 'unit', 'kg', 'is_active', 1,
            'created_at', '2026-12-08 07:04:00', 'updated_at', '2026-12-08 07:04:00'))));
    IF res->'results'->0->>'code' <> 'unknown_material' OR res->'results'->1->>'status' <> 'applied' THEN RAISE EXCEPTION '2f: %', res->'results'; END IF;
    res := pg_temp.push(r1, d1, jsonb_build_array(
        pg_temp.e('raw_material_purchases', 'insert', p1, jsonb_build_object('raw_material_id', m1, 'quantity', 2.5, 'unit_cost', 4000, 'total_cost', 10000,
            'purchase_date', '2026-12-08 07:30:00', 'created_at', '2026-12-08 07:30:00', 'updated_at', '2026-12-08 07:30:00'))));
    IF res->'results'->0->>'status' <> 'applied' THEN RAISE EXCEPTION '2f the retried purchase must apply: %', res->'results'->0; END IF;

    RAISE NOTICE '027 section 2 (out of order) ok';

    ---------------------------------------------------------------------------------------------------------------
    -- 3. LARGE BATCHES (restaurant r3)
    ---------------------------------------------------------------------------------------------------------------
    -- 3a. 1,000 new entries = the maximum of one push
    t0 := clock_timestamp();
    res := pg_temp.push_range(r3, d3, 1, 1000, '2026-12-08 09:00:00');
    PERFORM pg_temp.note('3a push 1000 new', 1000, t0);
    IF NOT (res->>'ok')::boolean OR pg_temp.n_status(res, 'applied') <> 1000 OR (res->>'errors')::int <> 0 THEN
        RAISE EXCEPTION '3a expected 1000 applied: %', left(res::text, 300);
    END IF;

    -- 3b. 1,001 entries are refused as a whole; nothing is written
    n0 := pg_temp.logn(r3);
    res := pg_temp.push_range(r3, d3, 1001, 2001, '2026-12-08 09:00:00');
    IF (res->>'ok')::boolean OR res->>'error' <> 'batch_too_large' THEN RAISE EXCEPTION '3b expected batch_too_large: %', left(res::text, 300); END IF;
    IF pg_temp.logn(r3) <> n0 OR (SELECT count(*) FROM expenses WHERE restaurant_id = r3::uuid) <> 1000 THEN RAISE EXCEPTION '3b a refused batch wrote rows'; END IF;

    -- 3c. the other 4,000 rows in 4 batches (5,000 in total)
    FOR b IN 2..5 LOOP
        t0 := clock_timestamp();
        res := pg_temp.push_range(r3, d3, (b - 1) * 1000 + 1, b * 1000, '2026-12-08 09:00:00');
        PERFORM pg_temp.note('3c push batch ' || b || ' of 5', 1000, t0);
        IF pg_temp.n_status(res, 'applied') <> 1000 OR (res->>'errors')::int <> 0 THEN RAISE EXCEPTION '3c batch %: %', b, left(res::text, 300); END IF;
    END LOOP;
    IF (SELECT count(*) FROM expenses WHERE restaurant_id = r3::uuid) <> 5000 THEN RAISE EXCEPTION '3c expected 5000 expenses'; END IF;
    IF (SELECT sum(amount) FROM expenses WHERE restaurant_id = r3::uuid) <> 13002500 THEN RAISE EXCEPTION '3c amounts differ (expected 13002500)'; END IF;
    IF pg_temp.logn(r3) <> 5000 THEN RAISE EXCEPTION '3c expected 5000 log rows, got %', pg_temp.logn(r3); END IF;
    IF (SELECT count(DISTINCT seq) FROM change_log WHERE restaurant_id = r3::uuid) <> 5000 THEN RAISE EXCEPTION '3c seq values are not unique'; END IF;
    -- the log is in entry order: record ids rise with seq
    IF (SELECT count(*) FROM (SELECT record_id, lag(record_id) OVER (ORDER BY seq) AS prev FROM change_log WHERE restaurant_id = r3::uuid) s
        WHERE prev IS NOT NULL AND prev >= record_id) <> 0 THEN RAISE EXCEPTION '3c change_log is not in push order'; END IF;

    -- 3d. the same 5,000 rows again: all replays, no new log rows
    t0 := clock_timestamp();
    FOR b IN 1..5 LOOP
        res := pg_temp.push_range(r3, d3, (b - 1) * 1000 + 1, b * 1000, '2026-12-08 09:00:00');
        IF pg_temp.n_code(res, 'ignored', 'already_applied') <> 1000 OR pg_temp.n_status(res, 'applied') <> 0 THEN
            RAISE EXCEPTION '3d batch %: expected 1000 ignored/already_applied: %', b, left(res::text, 300);
        END IF;
    END LOOP;
    PERFORM pg_temp.note('3d replay 5 x 1000', 5000, t0);
    IF pg_temp.logn(r3) <> 5000 THEN RAISE EXCEPTION '3d a replay wrote change_log rows'; END IF;

    -- 3e. two other devices read all 5,000 rows: page size 1000, then 500 (default)
    t0 := clock_timestamp();
    pages := pg_temp.pull_all('B', r3, d3b, 1000);
    PERFORM pg_temp.note('3e pull 5000, pages of 1000', 5000, t0);
    IF pages NOT BETWEEN 5 AND 6 THEN RAISE EXCEPTION '3e expected 5 or 6 pages of 1000, got %', pages; END IF;
    t0 := clock_timestamp();
    pages := pg_temp.pull_all('C', r3, d3c, 500);
    PERFORM pg_temp.note('3e pull 5000, pages of 500', 5000, t0);
    IF pages NOT BETWEEN 10 AND 11 THEN RAISE EXCEPTION '3e expected 10 or 11 pages of 500, got %', pages; END IF;
    IF (SELECT count(*) FROM pulled WHERE dev = 'B') <> 5000 OR (SELECT count(DISTINCT record_id) FROM pulled WHERE dev = 'B') <> 5000 THEN
        RAISE EXCEPTION '3e device B must receive 5000 distinct rows';
    END IF;
    IF (SELECT count(*) FROM pulled WHERE dev = 'C') <> 5000 OR (SELECT count(DISTINCT record_id) FROM pulled WHERE dev = 'C') <> 5000 THEN
        RAISE EXCEPTION '3e device C must receive 5000 distinct rows';
    END IF;
    IF (SELECT count(*) FROM (SELECT record_id, lag(record_id) OVER (PARTITION BY dev ORDER BY n) AS prev FROM pulled) s
        WHERE prev IS NOT NULL AND prev >= record_id) <> 0 THEN RAISE EXCEPTION '3e rows arrived out of log order'; END IF;

    -- 3f. 1,000 versions of ONE record in scrambled order (k = (i*7) mod 1000 is a permutation of 0..999)
    SELECT jsonb_agg(pg_temp.mk_exp(pg_temp.eid(9000), 1 + ((i * 7) % 1000),
               to_char(timestamp '2026-12-08 12:00:00' + ((i * 7) % 1000) * interval '1 second', 'YYYY-MM-DD HH24:MI:SS')) ORDER BY i)
      INTO entries FROM generate_series(0, 999) AS i;
    -- an entry applies exactly when it is newer than every earlier arrival (a new high)
    SELECT count(*)::int INTO exp_applied FROM (
        SELECT (i * 7) % 1000 AS k,
               max((i * 7) % 1000) OVER (ORDER BY i ROWS BETWEEN UNBOUNDED PRECEDING AND 1 PRECEDING) AS prev_max
        FROM generate_series(0, 999) AS i) s
    WHERE prev_max IS NULL OR k > prev_max;
    t0 := clock_timestamp();
    res := pg_temp.push(r3, d3, entries);
    PERFORM pg_temp.note('3f 1000 scrambled versions of one record', 1000, t0);
    IF pg_temp.n_status(res, 'applied') <> exp_applied OR pg_temp.n_code(res, 'ignored', 'older_than_server') <> 1000 - exp_applied OR (res->>'errors')::int <> 0 THEN
        RAISE EXCEPTION '3f expected % applied and % older_than_server: %', exp_applied, 1000 - exp_applied, left(res::text, 300);
    END IF;
    IF (SELECT amount FROM expenses WHERE id = pg_temp.eid(9000)::uuid) <> 1000
       OR (SELECT updated_at FROM expenses WHERE id = pg_temp.eid(9000)::uuid) <> '2026-12-08 12:16:39+00' THEN
        RAISE EXCEPTION '3f the stored row is not the newest version';
    END IF;
    IF pg_temp.logn_rec(r3, pg_temp.eid(9000)) <> exp_applied THEN RAISE EXCEPTION '3f log rows <> applied entries'; END IF;

    -- 3g. the tail of the log holds exactly the applied 3f entries (nothing lost or doubled)
    IF (SELECT jsonb_array_length(pull_changes(r3::uuid, d3b::uuid,
            (SELECT min(seq) FROM change_log WHERE restaurant_id = r3::uuid AND record_id = pg_temp.eid(9000)) - 1, 1000, false)->'changes')) <> exp_applied THEN
        RAISE EXCEPTION '3g the tail of the log is not the applied 3f entries';
    END IF;

    RAISE NOTICE '027 section 3 (large batches) ok';

    -- TIMING SUMMARY (copy into docs/PROGRESS.md)
    RAISE NOTICE '--- TIMING SUMMARY (whole test % ms) ---', round(extract(epoch FROM clock_timestamp() - sec_start) * 1000);
    FOR rec IN SELECT x.label, x.entries, x.ms FROM timings x ORDER BY x.n LOOP
        RAISE NOTICE '%: % entries, % ms (% entries/s)', rec.label, rec.entries, rec.ms,
            CASE WHEN rec.ms > 0 THEN round(rec.entries / (rec.ms / 1000.0)) END;
    END LOOP;
END $$;

DO $$ BEGIN RAISE NOTICE '027_batches_test: all checks passed'; END $$;
ROLLBACK;
