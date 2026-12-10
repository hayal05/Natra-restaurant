-- Test for the whole sync server (P2-26): two devices of one restaurant push and pull and must end with identical data.
-- Owner/superuser, after 001-025. Rolled back. Run: psql -v ON_ERROR_STOP=1 -f postgres/tests/026_two_devices_test.sql
--
-- HOW IT WORKS
--   Each "device" is a set of rows in the temp table dev_rows (what its local SQLite would hold) plus a cursor in dev_cursor.
--   pg_temp.push() calls push_changes and then stores the pushed rows locally (a device always keeps what it wrote);
--   pg_temp.pull() loops pull_changes page by page (limit 3, so paging is exercised) and applies each change with the
--   client rule "last write wins on updated_at, a tie is applied". Nothing in the server is touched except through
--   push_changes / pull_changes, exactly like the real client.
--
-- SCENARIO (all instants fixed, 2026-12-08, no closed month)
--   1. A pushes 7 rows (user, waiter, category, item, material, purchase, expense).      2. B joins: pulls everything.
--   3. B pushes 6 rows incl. a sale with its line.                                       4. A pulls, then BOTH work offline:
--      A settles B's sale (10:30), records a second sale, edits expense X1 (12:00);
--      B reverses the same sale (10:45), edits X1 too but OLDER (11:00), adds a waiter.
--      A syncs first, then B (server: reversal + first settlement merge; B's old X1 edit is ignored).
--   5. Both pull. FINDING recorded by this test: with the default pull (own changes skipped) B never receives the merged
--      row of the sale it pushed itself (the log row carries B's device id), so B stays one step behind A. The client
--      must therefore re-read its own merged rows (pull with p_include_own = true), or push_changes must return them.
--      The test shows the gap (NOTICE) and asserts convergence after the include_own pull. See PROGRESS.md.
BEGIN;
SET LOCAL TIME ZONE 'UTC';

CREATE TEMP TABLE dev_rows (dev text, table_name text, record_id text, payload jsonb, upd timestamptz,
                            PRIMARY KEY (dev, table_name, record_id)) ON COMMIT DROP;
CREATE TEMP TABLE dev_cursor (dev text PRIMARY KEY, cur bigint NOT NULL) ON COMMIT DROP;

-- client rule: apply when not older than what the device already has
CREATE FUNCTION pg_temp.local_put(p_dev text, p_tbl text, p_id text, p jsonb) RETURNS void LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO dev_rows AS d (dev, table_name, record_id, payload, upd)
    VALUES (p_dev, p_tbl, lower(p_id), p, (p->>'updated_at')::timestamptz)
    ON CONFLICT (dev, table_name, record_id) DO UPDATE SET payload = EXCLUDED.payload, upd = EXCLUDED.upd
    WHERE EXCLUDED.upd >= d.upd;
END $$;

CREATE FUNCTION pg_temp.e(tbl text, op text, id text, pl jsonb) RETURNS jsonb LANGUAGE sql AS $$
    SELECT jsonb_build_object('table_name', tbl, 'operation', op, 'record_id', id, 'payload', jsonb_build_object('id', id) || pl)
$$;

CREATE FUNCTION pg_temp.push(p_dev text, rid text, did text, entries jsonb) RETURNS jsonb LANGUAGE plpgsql AS $$
DECLARE res jsonb; x jsonb;
BEGIN
    res := push_changes(jsonb_build_object('restaurant_id', rid, 'device_id', did, 'entries', entries));
    IF NOT (res->>'ok')::boolean THEN RAISE EXCEPTION 'push refused: %', res; END IF;
    FOR x IN SELECT * FROM jsonb_array_elements(entries) LOOP
        PERFORM pg_temp.local_put(p_dev, x->>'table_name', x->>'record_id', x->'payload');
    END LOOP;
    RETURN res;
END $$;

CREATE FUNCTION pg_temp.n_status(res jsonb, s text) RETURNS int LANGUAGE sql AS $$
    SELECT count(*)::int FROM jsonb_array_elements(res->'results') x WHERE x->>'status' = s
$$;

-- returns the number of pages read
CREATE FUNCTION pg_temp.pull(p_dev text, rid text, did text, own boolean, lim int, from_zero boolean DEFAULT false) RETURNS int
LANGUAGE plpgsql AS $$
DECLARE cur bigint; r jsonb; c jsonb; pages int := 0;
BEGIN
    cur := CASE WHEN from_zero THEN 0 ELSE coalesce((SELECT k.cur FROM dev_cursor k WHERE k.dev = p_dev), 0) END;
    LOOP
        r := pull_changes(rid::uuid, did::uuid, cur, lim, own);
        IF NOT (r->>'ok')::boolean THEN RAISE EXCEPTION 'pull refused: %', r; END IF;
        FOR c IN SELECT * FROM jsonb_array_elements(r->'changes') LOOP
            PERFORM pg_temp.local_put(p_dev, c->>'table_name', c->>'record_id', c->'payload');
        END LOOP;
        cur := (r->>'next_cursor')::bigint;
        pages := pages + 1;
        EXIT WHEN NOT (r->>'has_more')::boolean;
        IF pages > 100 THEN RAISE EXCEPTION 'pull does not end'; END IF;
    END LOOP;
    INSERT INTO dev_cursor AS k (dev, cur) VALUES (p_dev, cur)
    ON CONFLICT (dev) DO UPDATE SET cur = greatest(k.cur, EXCLUDED.cur);
    RETURN pages;
END $$;

-- same data on both sides: drop the keys only the server adds and write every timestamp in one format
CREATE FUNCTION pg_temp.norm(p jsonb) RETURNS jsonb LANGUAGE sql AS $$
    SELECT coalesce(jsonb_object_agg(e.k, CASE WHEN jsonb_typeof(e.v) = 'string' AND (e.v #>> '{}') ~ '^\d{4}-\d\d-\d\d[ T]\d\d:\d\d'
                                               THEN to_jsonb(to_char(((e.v #>> '{}')::timestamptz) AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS.US'))
                                               ELSE e.v END), '{}'::jsonb)
    FROM jsonb_each(p - 'restaurant_id' - 'device_id') AS e(k, v)
$$;

-- number of rows that differ between two devices (0 = identical)
CREATE FUNCTION pg_temp.diff(a text, b text) RETURNS int LANGUAGE sql AS $$
    SELECT count(*)::int FROM (
        (SELECT table_name, record_id, pg_temp.norm(payload) FROM dev_rows WHERE dev = a
         EXCEPT SELECT table_name, record_id, pg_temp.norm(payload) FROM dev_rows WHERE dev = b)
        UNION ALL
        (SELECT table_name, record_id, pg_temp.norm(payload) FROM dev_rows WHERE dev = b
         EXCEPT SELECT table_name, record_id, pg_temp.norm(payload) FROM dev_rows WHERE dev = a)) d
$$;

DO $$
DECLARE
    r1  constant text := '11111111-1111-4111-8111-111111111111';
    da  constant text := 'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa';
    db  constant text := 'bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb';
    u1  constant text := 'c1000000-0000-4000-8000-000000000001';
    w1  constant text := '10000000-0000-4000-8000-000000000001';
    w2  constant text := '10000000-0000-4000-8000-000000000002';
    w3  constant text := '10000000-0000-4000-8000-000000000003';
    c1  constant text := '20000000-0000-4000-8000-000000000001';
    i1  constant text := '30000000-0000-4000-8000-000000000001';
    i2  constant text := '30000000-0000-4000-8000-000000000002';
    m1  constant text := '40000000-0000-4000-8000-000000000001';
    p1  constant text := '50000000-0000-4000-8000-000000000001';
    p2  constant text := '50000000-0000-4000-8000-000000000002';
    x1  constant text := '60000000-0000-4000-8000-000000000001';
    x2  constant text := '60000000-0000-4000-8000-000000000002';
    s1  constant text := '70000000-0000-4000-8000-000000000001';
    s2  constant text := '70000000-0000-4000-8000-000000000002';
    l1  constant text := '80000000-0000-4000-8000-000000000001';
    l2  constant text := '80000000-0000-4000-8000-000000000002';
    hh  constant text := '$2b$12$' || repeat('a', 53);
    res jsonb; n int; pages int; sale jsonb; gap int; ts text;
BEGIN
    -- 1. device A starts the restaurant
    res := pg_temp.push('A', r1, da, jsonb_build_array(
        pg_temp.e('users', 'insert', u1, jsonb_build_object('username', 'owner', 'password_hash', hh, 'full_name', 'Owner', 'role', 'admin',
            'is_active', 1, 'created_at', '2026-12-08 07:00:00', 'updated_at', '2026-12-08 07:00:00')),
        pg_temp.e('waiters', 'insert', w1, jsonb_build_object('full_name', 'Abel', 'phone', '0911', 'is_active', 1,
            'created_at', '2026-12-08 07:01:00', 'updated_at', '2026-12-08 07:01:00')),
        pg_temp.e('categories', 'insert', c1, jsonb_build_object('name', 'Drinks', 'created_at', '2026-12-08 07:02:00', 'updated_at', '2026-12-08 07:02:00')),
        pg_temp.e('items', 'insert', i1, jsonb_build_object('name', 'Cola', 'type', 'ready_made', 'category_id', c1, 'purchase_cost', 1000,
            'selling_price', 2500, 'is_active', 1, 'created_at', '2026-12-08 07:03:00', 'updated_at', '2026-12-08 07:03:00')),
        pg_temp.e('raw_materials', 'insert', m1, jsonb_build_object('name', 'Flour', 'unit', 'kg', 'is_active', 1,
            'created_at', '2026-12-08 07:04:00', 'updated_at', '2026-12-08 07:04:00')),
        pg_temp.e('raw_material_purchases', 'insert', p1, jsonb_build_object('raw_material_id', m1, 'quantity', 2.5, 'unit_cost', 4000,
            'total_cost', 10000, 'purchase_date', '2026-12-08 07:30:00', 'created_at', '2026-12-08 07:30:00', 'updated_at', '2026-12-08 07:30:00')),
        pg_temp.e('expenses', 'insert', x1, jsonb_build_object('category', 'Rent', 'amount', 1500, 'expense_date', '2026-12-08 08:00:00',
            'created_at', '2026-12-08 08:00:00', 'updated_at', '2026-12-08 08:00:00'))));
    IF pg_temp.n_status(res, 'applied') <> 7 THEN RAISE EXCEPTION '1 expected 7 applied: %', res; END IF;

    -- 2. device B joins and pulls everything (3 rows per page)
    pages := pg_temp.pull('B', r1, db, false, 3);
    IF pages < 3 THEN RAISE EXCEPTION '2a expected at least 3 pages, got %', pages; END IF;
    IF (SELECT count(*) FROM dev_rows WHERE dev = 'B') <> 7 THEN RAISE EXCEPTION '2b B has % rows', (SELECT count(*) FROM dev_rows WHERE dev = 'B'); END IF;
    IF pg_temp.diff('A', 'B') <> 0 THEN RAISE EXCEPTION '2c A and B differ after the first pull'; END IF;
    IF pg_temp.pull('B', r1, db, false, 3) <> 1 OR (SELECT count(*) FROM dev_rows WHERE dev = 'B') <> 7 THEN RAISE EXCEPTION '2d a second pull must be an empty single page'; END IF;

    -- 3. B pushes a waiter, an item, a sale with its line, a purchase and an expense
    res := pg_temp.push('B', r1, db, jsonb_build_array(
        pg_temp.e('waiters', 'insert', w2, jsonb_build_object('full_name', 'Sara', 'is_active', 1, 'created_at', '2026-12-08 09:00:00', 'updated_at', '2026-12-08 09:00:00')),
        pg_temp.e('items', 'insert', i2, jsonb_build_object('name', 'Water', 'type', 'ready_made', 'purchase_cost', 300, 'selling_price', 800,
            'is_active', 1, 'created_at', '2026-12-08 09:01:00', 'updated_at', '2026-12-08 09:01:00')),
        pg_temp.e('sales', 'insert', s1, jsonb_build_object('waiter_id', w1, 'user_id', u1, 'total_quantity', 2, 'total_amount', 5000, 'total_cost', 2000,
            'total_profit', 3000, 'payment_method', 'cash', 'is_settled', 0, 'is_reversed', 0,
            'created_at', '2026-12-08 10:00:00', 'updated_at', '2026-12-08 10:00:00')),
        pg_temp.e('sale_items', 'insert', l1, jsonb_build_object('sale_id', s1, 'item_id', i1, 'item_name', 'Cola', 'item_type', 'ready_made',
            'quantity', 2, 'unit_price', 2500, 'unit_cost', 1000, 'line_total', 5000, 'line_cost', 2000,
            'created_at', '2026-12-08 10:00:00', 'updated_at', '2026-12-08 10:00:00')),
        pg_temp.e('raw_material_purchases', 'insert', p2, jsonb_build_object('raw_material_id', m1, 'quantity', 1.0, 'unit_cost', 4100,
            'total_cost', 4100, 'purchase_date', '2026-12-08 09:30:00', 'created_at', '2026-12-08 09:30:00', 'updated_at', '2026-12-08 09:30:00')),
        pg_temp.e('expenses', 'insert', x2, jsonb_build_object('category', 'Power', 'amount', 700, 'expense_date', '2026-12-08 09:45:00',
            'created_at', '2026-12-08 09:45:00', 'updated_at', '2026-12-08 09:45:00'))));
    IF pg_temp.n_status(res, 'applied') <> 6 THEN RAISE EXCEPTION '3 expected 6 applied: %', res; END IF;

    -- 4. A pulls B's work, then both go on offline
    PERFORM pg_temp.pull('A', r1, da, false, 3);
    IF pg_temp.diff('A', 'B') <> 0 THEN RAISE EXCEPTION '4a A and B differ after A pulled'; END IF;
    IF (SELECT count(*) FROM dev_rows WHERE dev = 'A') <> 13 THEN RAISE EXCEPTION '4b A has % rows', (SELECT count(*) FROM dev_rows WHERE dev = 'A'); END IF;

    -- 4c. A syncs first: settles S1 (10:30), second sale S2 with line, edits X1 (12:00)
    SELECT payload INTO sale FROM dev_rows WHERE dev = 'A' AND table_name = 'sales' AND record_id = s1;
    res := pg_temp.push('A', r1, da, jsonb_build_array(
        pg_temp.e('sales', 'update', s1, sale || jsonb_build_object('is_settled', 1, 'settled_at', '2026-12-08 10:30:00', 'updated_at', '2026-12-08 10:30:00')),
        pg_temp.e('sales', 'insert', s2, jsonb_build_object('waiter_id', w1, 'user_id', u1, 'total_quantity', 1, 'total_amount', 2500, 'total_cost', 1000,
            'total_profit', 1500, 'payment_method', 'cash', 'is_settled', 0, 'is_reversed', 0,
            'created_at', '2026-12-08 11:00:00', 'updated_at', '2026-12-08 11:00:00')),
        pg_temp.e('sale_items', 'insert', l2, jsonb_build_object('sale_id', s2, 'item_id', i1, 'item_name', 'Cola', 'item_type', 'ready_made',
            'quantity', 1, 'unit_price', 2500, 'unit_cost', 1000, 'line_total', 2500, 'line_cost', 1000,
            'created_at', '2026-12-08 11:00:00', 'updated_at', '2026-12-08 11:00:00')),
        pg_temp.e('expenses', 'update', x1, jsonb_build_object('category', 'Rent', 'amount', 1800, 'expense_date', '2026-12-08 08:00:00',
            'created_at', '2026-12-08 08:00:00', 'updated_at', '2026-12-08 12:00:00'))));
    IF pg_temp.n_status(res, 'applied') <> 4 THEN RAISE EXCEPTION '4c expected 4 applied: %', res; END IF;

    -- 4d. B (has not pulled) syncs second: reverses the same sale (10:45), an OLDER edit of X1 (11:00), a new waiter
    SELECT payload INTO sale FROM dev_rows WHERE dev = 'B' AND table_name = 'sales' AND record_id = s1;
    res := pg_temp.push('B', r1, db, jsonb_build_array(
        pg_temp.e('sales', 'update', s1, sale || jsonb_build_object('is_reversed', 1, 'reversed_at', '2026-12-08 10:45:00', 'updated_at', '2026-12-08 10:45:00')),
        pg_temp.e('expenses', 'update', x1, jsonb_build_object('category', 'Rent', 'amount', 1600, 'expense_date', '2026-12-08 08:00:00',
            'created_at', '2026-12-08 08:00:00', 'updated_at', '2026-12-08 11:00:00')),
        pg_temp.e('waiters', 'insert', w3, jsonb_build_object('full_name', 'Dawit', 'is_active', 1, 'created_at', '2026-12-08 11:30:00', 'updated_at', '2026-12-08 11:30:00'))));
    IF res->'results'->0->>'status' <> 'applied' THEN RAISE EXCEPTION '4d reversal: %', res->'results'->0; END IF;
    IF res->'results'->1->>'status' <> 'ignored' OR res->'results'->1->>'code' <> 'older_than_server' THEN RAISE EXCEPTION '4d old edit: %', res->'results'->1; END IF;
    IF res->'results'->2->>'status' <> 'applied' THEN RAISE EXCEPTION '4d waiter: %', res->'results'->2; END IF;

    -- the server already holds the merge: reversed AND settled, first settlement kept, newest expense edit
    IF NOT (SELECT is_reversed AND is_settled FROM sales WHERE id = s1::uuid) THEN RAISE EXCEPTION '4e server sale not merged'; END IF;
    IF (SELECT settled_at FROM sales WHERE id = s1::uuid) <> '2026-12-08 10:30:00+00' THEN RAISE EXCEPTION '4f settlement time moved'; END IF;
    IF (SELECT amount FROM expenses WHERE id = x1::uuid) <> 1800 THEN RAISE EXCEPTION '4g newest expense edit lost'; END IF;

    -- 5. both pull with the default rule (own changes skipped)
    PERFORM pg_temp.pull('A', r1, da, false, 3);
    PERFORM pg_temp.pull('B', r1, db, false, 3);
    gap := pg_temp.diff('A', 'B');
    RAISE NOTICE '5a FINDING: with the default pull B is % row(s) behind A (the merged sale it pushed itself)', gap;
    IF gap > 2 THEN RAISE EXCEPTION '5b more than the merged sale differs (% rows)', gap; END IF;

    -- 5c. the repair the client must do: re-read its own rows (include_own = true) from the start
    PERFORM pg_temp.pull('B', r1, db, true, 3, true);
    IF pg_temp.diff('A', 'B') <> 0 THEN RAISE EXCEPTION '5c A and B still differ after the include_own pull (% rows)', pg_temp.diff('A', 'B'); END IF;

    -- 6. identical data, and it is the data the server holds
    IF (SELECT count(*) FROM dev_rows WHERE dev = 'A') <> 16 OR (SELECT count(*) FROM dev_rows WHERE dev = 'B') <> 16 THEN
        RAISE EXCEPTION '6a expected 16 rows each, A % B %', (SELECT count(*) FROM dev_rows WHERE dev = 'A'), (SELECT count(*) FROM dev_rows WHERE dev = 'B');
    END IF;
    FOR n IN 1..2 LOOP
        SELECT pg_temp.norm(payload) INTO sale FROM dev_rows WHERE dev = CASE n WHEN 1 THEN 'A' ELSE 'B' END AND table_name = 'sales' AND record_id = s1;
        IF (sale->>'is_settled')::int <> 1 OR (sale->>'is_reversed')::int <> 1 THEN RAISE EXCEPTION '6b device % lacks the merged flags: %', n, sale; END IF;
        IF sale->>'settled_at' <> '2026-12-08 10:30:00.000000' OR sale->>'reversed_at' <> '2026-12-08 10:45:00.000000' THEN RAISE EXCEPTION '6c device % times: %', n, sale; END IF;
        IF (SELECT (payload->>'amount')::int FROM dev_rows WHERE dev = CASE n WHEN 1 THEN 'A' ELSE 'B' END AND table_name = 'expenses' AND record_id = x1) <> 1800 THEN
            RAISE EXCEPTION '6d device % has the wrong X1', n;
        END IF;
    END LOOP;
    IF (SELECT count(*) FROM users WHERE restaurant_id = r1::uuid) <> 1 OR (SELECT count(*) FROM waiters WHERE restaurant_id = r1::uuid) <> 3
       OR (SELECT count(*) FROM categories WHERE restaurant_id = r1::uuid) <> 1 OR (SELECT count(*) FROM items WHERE restaurant_id = r1::uuid) <> 2
       OR (SELECT count(*) FROM raw_materials WHERE restaurant_id = r1::uuid) <> 1 OR (SELECT count(*) FROM raw_material_purchases WHERE restaurant_id = r1::uuid) <> 2
       OR (SELECT count(*) FROM expenses WHERE restaurant_id = r1::uuid) <> 2 OR (SELECT count(*) FROM sales WHERE restaurant_id = r1::uuid) <> 2
       OR (SELECT count(*) FROM sale_items WHERE restaurant_id = r1::uuid) <> 2 THEN
        RAISE EXCEPTION '6e server table counts are not 1/3/1/2/1/2/2/2/2';
    END IF;
    -- every server row exists on both devices
    IF (SELECT count(*) FROM dev_rows WHERE dev = 'A') <> (SELECT count(*) FROM (
            SELECT id FROM users WHERE restaurant_id = r1::uuid UNION ALL SELECT id FROM waiters WHERE restaurant_id = r1::uuid
            UNION ALL SELECT id FROM categories WHERE restaurant_id = r1::uuid UNION ALL SELECT id FROM items WHERE restaurant_id = r1::uuid
            UNION ALL SELECT id FROM raw_materials WHERE restaurant_id = r1::uuid UNION ALL SELECT id FROM raw_material_purchases WHERE restaurant_id = r1::uuid
            UNION ALL SELECT id FROM expenses WHERE restaurant_id = r1::uuid UNION ALL SELECT id FROM sales WHERE restaurant_id = r1::uuid
            UNION ALL SELECT id FROM sale_items WHERE restaurant_id = r1::uuid) s) THEN
        RAISE EXCEPTION '6f device rows and server rows differ in number';
    END IF;

    -- 7. change_log: 7 + 6 + 4 + 2 applied entries; the ignored old edit is absent; nothing from another restaurant
    IF (SELECT count(*) FROM change_log WHERE restaurant_id = r1::uuid) <> 19 THEN RAISE EXCEPTION '7a change_log has % rows', (SELECT count(*) FROM change_log WHERE restaurant_id = r1::uuid); END IF;
    IF (SELECT count(*) FROM change_log WHERE restaurant_id = r1::uuid AND table_name = 'expenses' AND record_id = x1) <> 2 THEN RAISE EXCEPTION '7b X1 should have 2 log rows (insert + A edit)'; END IF;

    -- 8. a third pull by both is empty (everything delivered), and each device row has a registered device
    IF (SELECT jsonb_array_length(pull_changes(r1::uuid, da::uuid, (SELECT cur FROM dev_cursor WHERE dev = 'A'), 100, true)->'changes')) <> 0 THEN RAISE EXCEPTION '8a A is not at the head'; END IF;
    IF (SELECT count(*) FROM devices WHERE restaurant_id = r1::uuid) <> 2 THEN RAISE EXCEPTION '8b expected 2 devices'; END IF;

    IF schema_version() < 25 THEN RAISE EXCEPTION 'schema_version() < 25'; END IF;
END $$;

DO $$ BEGIN RAISE NOTICE '026_two_devices_test: all checks passed'; END $$;
ROLLBACK;
