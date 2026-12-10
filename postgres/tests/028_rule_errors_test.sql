-- Test for the per-entry error answers of push_changes (P2-28). Owner/superuser, after 001-025. Rolled back.
-- Run: psql -v ON_ERROR_STOP=1 -f postgres/tests/028_rule_errors_test.sql
--
-- ONE mixed batch holds 20 bad entries (one per rule / error code) and 1 good entry. For every bad entry the test checks:
--   status 'error', the expected `code`, a non-empty `message`, the entry's own `index`, `queue_id`, `table_name`, `record_id`
--   (so the client can tell WHICH entry failed and why), and that nothing was written or logged for it. The good entry in
--   the same batch is applied (an error never blocks its neighbours). Codes covered:
--   invalid_entry (5 shapes), invalid_value (2), id_belongs_to_other_restaurant, unique_conflict, unknown_category,
--   unknown_waiter, unknown_user, unknown_sale, unknown_item, unknown_material, month_closed, reversal_window_expired,
--   invalid_password_hash, password_change_not_allowed, not_implemented.
--   Then the whole-batch errors (`ok` false): invalid_batch, invalid_restaurant_id, invalid_device_id, invalid_entries,
--   batch_too_large, device_belongs_to_other_restaurant. (already_applied / older_than_server are `ignored`, see 027.)
BEGIN;
SET LOCAL TIME ZONE 'UTC';

CREATE FUNCTION pg_temp.e(tbl text, op text, id text, pl jsonb) RETURNS jsonb LANGUAGE sql AS $$
    SELECT jsonb_build_object('table_name', tbl, 'operation', op, 'record_id', id, 'payload', jsonb_build_object('id', id) || pl)
$$;
CREATE FUNCTION pg_temp.push(rid text, did text, entries jsonb) RETURNS jsonb LANGUAGE sql AS $$
    SELECT push_changes(jsonb_build_object('restaurant_id', rid, 'device_id', did, 'entries', entries))
$$;
CREATE FUNCTION pg_temp.n_status(res jsonb, s text) RETURNS int LANGUAGE sql AS $$
    SELECT count(*)::int FROM jsonb_array_elements(res->'results') x WHERE x->>'status' = s
$$;
-- one bad entry: right position, status, code, non-empty message, identity echoed
CREATE FUNCTION pg_temp.chk(res jsonb, idx int, code text, entry jsonb) RETURNS void LANGUAGE plpgsql AS $$
DECLARE x jsonb := res->'results'->idx;
BEGIN
    IF x->>'status' <> 'error' OR x->>'code' <> code THEN RAISE EXCEPTION 'entry %: expected error/% got %', idx, code, x; END IF;
    IF length(coalesce(x->>'message', '')) < 8 THEN RAISE EXCEPTION 'entry % (%): message missing or too short: %', idx, code, x; END IF;
    IF (x->>'index')::int <> idx OR x->>'queue_id' <> (1000 + idx)::text THEN RAISE EXCEPTION 'entry %: index/queue_id not echoed: %', idx, x; END IF;
    IF x->>'table_name' IS DISTINCT FROM entry->>'table_name' OR x->>'record_id' IS DISTINCT FROM entry->>'record_id' THEN
        RAISE EXCEPTION 'entry %: table_name/record_id not echoed: %', idx, x;
    END IF;
    IF x ? 'seq' THEN RAISE EXCEPTION 'entry %: an error must not carry a log seq: %', idx, x; END IF;
END $$;
CREATE FUNCTION pg_temp.h(c text) RETURNS text LANGUAGE sql AS $$ SELECT '$2b$12$' || repeat(c, 53) $$;
CREATE FUNCTION pg_temp.total_rows() RETURNS bigint LANGUAGE sql AS $$
    SELECT (SELECT count(*) FROM users) + (SELECT count(*) FROM waiters) + (SELECT count(*) FROM categories) + (SELECT count(*) FROM items)
         + (SELECT count(*) FROM raw_materials) + (SELECT count(*) FROM raw_material_purchases) + (SELECT count(*) FROM raw_material_month_closings)
         + (SELECT count(*) FROM expenses) + (SELECT count(*) FROM sales) + (SELECT count(*) FROM sale_items)
$$;

DO $$
DECLARE
    r1 constant text := '28000000-0000-4000-8000-000000000001';
    a1 constant text := '28a00000-0000-4000-8000-000000000001';
    r2 constant text := '28000000-0000-4000-8000-000000000002';
    b2 constant text := '28a00000-0000-4000-8000-000000000002';
    u1 constant text := 'c2800000-0000-4000-8000-000000000001';
    u9 constant text := 'c2800000-0000-4000-8000-000000000009';
    w1 constant text := '12800000-0000-4000-8000-000000000001';
    w9 constant text := '12800000-0000-4000-8000-000000000009';
    c1 constant text := '22800000-0000-4000-8000-000000000001';
    c2 constant text := '22800000-0000-4000-8000-000000000002';
    c9 constant text := '22800000-0000-4000-8000-000000000009';
    i2 constant text := '32800000-0000-4000-8000-000000000002';
    i9 constant text := '32800000-0000-4000-8000-000000000009';
    m1 constant text := '42800000-0000-4000-8000-000000000001';
    m9 constant text := '42800000-0000-4000-8000-000000000009';
    p1 constant text := '52800000-0000-4000-8000-000000000001';
    cl constant text := '92800000-0000-4000-8000-000000000001';
    s1 constant text := '72800000-0000-4000-8000-000000000001';
    s2 constant text := '72800000-0000-4000-8000-000000000002';
    s3 constant text := '72800000-0000-4000-8000-000000000003';
    s9 constant text := '72800000-0000-4000-8000-000000000009';
    l1 constant text := '82800000-0000-4000-8000-000000000001';
    l2 constant text := '82800000-0000-4000-8000-000000000002';
    x1 constant text := '62800000-0000-4000-8000-000000000001';
    x2 constant text := '62800000-0000-4000-8000-000000000002';
    x3 constant text := '62800000-0000-4000-8000-000000000003';
    xo constant text := '62800000-0000-4000-8000-0000000000a0';
    au constant text := 'a2800000-0000-4000-8000-000000000001';
    ents jsonb := '[]'::jsonb; res jsonb; i int; rows0 bigint; log0 int;
    sale_ts constant text := '2026-12-08 08:00:00';
BEGIN
    -- SETUP. Restaurant 1: user, waiter, category, material, a CLOSED November, a sale. Restaurant 2: one expense.
    res := pg_temp.push(r1, a1, jsonb_build_array(
        pg_temp.e('users', 'insert', u1, jsonb_build_object('username', 'owner28', 'password_hash', pg_temp.h('a'), 'full_name', 'Owner', 'role', 'admin',
            'is_active', 1, 'created_at', '2026-12-08 07:00:00', 'updated_at', '2026-12-08 07:00:00')),
        pg_temp.e('waiters', 'insert', w1, jsonb_build_object('full_name', 'Abel', 'is_active', 1, 'created_at', '2026-12-08 07:01:00', 'updated_at', '2026-12-08 07:01:00')),
        pg_temp.e('categories', 'insert', c1, jsonb_build_object('name', 'Drinks28', 'created_at', '2026-12-08 07:02:00', 'updated_at', '2026-12-08 07:02:00')),
        pg_temp.e('raw_materials', 'insert', m1, jsonb_build_object('name', 'Flour28', 'unit', 'kg', 'is_active', 1, 'created_at', '2026-11-01 08:00:00', 'updated_at', '2026-11-01 08:00:00')),
        pg_temp.e('raw_material_month_closings', 'insert', cl, jsonb_build_object('period_month', '2026-11-01', 'status', 'draft',
            'created_at', '2026-11-01 08:00:00', 'updated_at', '2026-11-01 08:00:00')),
        pg_temp.e('raw_material_month_closings', 'update', cl, jsonb_build_object('period_month', '2026-11-01', 'status', 'closed', 'closed_at', '2026-12-01 10:00:00',
            'created_at', '2026-11-01 08:00:00', 'updated_at', '2026-12-01 10:00:00')),
        pg_temp.e('sales', 'insert', s1, jsonb_build_object('waiter_id', w1, 'user_id', u1, 'total_quantity', 1, 'total_amount', 2500, 'total_cost', 1000,
            'total_profit', 1500, 'payment_method', 'cash', 'is_settled', 0, 'is_reversed', 0, 'created_at', sale_ts, 'updated_at', sale_ts))));
    IF pg_temp.n_status(res, 'applied') <> 7 THEN RAISE EXCEPTION 'setup r1: %', res; END IF;
    res := pg_temp.push(r2, b2, jsonb_build_array(
        pg_temp.e('expenses', 'insert', xo, jsonb_build_object('category', 'Rent', 'amount', 900, 'expense_date', '2026-12-08 08:00:00',
            'created_at', '2026-12-08 08:00:00', 'updated_at', '2026-12-08 08:00:00'))));
    IF pg_temp.n_status(res, 'applied') <> 1 THEN RAISE EXCEPTION 'setup r2: %', res; END IF;

    rows0 := pg_temp.total_rows();
    log0  := (SELECT count(*) FROM change_log);

    -- THE MIXED BATCH: entry k carries queue_id 1000 + k. Entries 0-19 are bad, entry 20 is good.
    ents := jsonb_build_array(
      /* 0  invalid_entry: unknown table      */ jsonb_build_object('table_name', 'invoices', 'operation', 'insert', 'record_id', x1, 'payload', jsonb_build_object('id', x1)),
      /* 1  invalid_entry: bad operation      */ pg_temp.e('expenses', 'upsert', x1, '{}'::jsonb),
      /* 2  invalid_entry: record_id no UUID  */ jsonb_build_object('table_name', 'expenses', 'operation', 'insert', 'record_id', 'not-a-uuid', 'payload', jsonb_build_object('id', 'not-a-uuid')),
      /* 3  invalid_entry: payload id differs */ jsonb_build_object('table_name', 'expenses', 'operation', 'insert', 'record_id', x1, 'payload', jsonb_build_object('id', x2)),
      /* 4  invalid_entry: other restaurant   */ pg_temp.e('expenses', 'insert', x1, jsonb_build_object('restaurant_id', r2, 'category', 'Rent', 'amount', 5, 'expense_date', '2026-12-08 08:00:00', 'updated_at', '2026-12-08 09:00:00')),
      /* 5  invalid_value: amount 0           */ pg_temp.e('expenses', 'insert', x1, jsonb_build_object('category', 'Rent', 'amount', 0, 'expense_date', '2026-12-08 08:00:00', 'updated_at', '2026-12-08 09:00:00')),
      /* 6  invalid_value: category missing   */ pg_temp.e('expenses', 'insert', x2, jsonb_build_object('amount', 50, 'expense_date', '2026-12-08 08:00:00', 'updated_at', '2026-12-08 09:00:00')),
      /* 7  id of another restaurant          */ pg_temp.e('expenses', 'insert', xo, jsonb_build_object('category', 'Rent', 'amount', 50, 'expense_date', '2026-12-08 08:00:00', 'updated_at', '2026-12-08 10:00:00')),
      /* 8  unique_conflict: category name    */ pg_temp.e('categories', 'insert', c2, jsonb_build_object('name', 'Drinks28', 'created_at', '2026-12-08 09:00:00', 'updated_at', '2026-12-08 09:00:00')),
      /* 9  unknown_category                  */ pg_temp.e('items', 'insert', i2, jsonb_build_object('name', 'Juice28', 'type', 'ready_made', 'category_id', c9, 'purchase_cost', 500, 'selling_price', 1500,
                                                    'is_active', 1, 'created_at', '2026-12-08 09:00:00', 'updated_at', '2026-12-08 09:00:00')),
      /* 10 unknown_waiter                    */ pg_temp.e('sales', 'insert', s2, jsonb_build_object('waiter_id', w9, 'user_id', u1, 'total_quantity', 1, 'total_amount', 100, 'total_cost', 40,
                                                    'total_profit', 60, 'payment_method', 'cash', 'is_settled', 0, 'is_reversed', 0, 'created_at', '2026-12-08 09:00:00', 'updated_at', '2026-12-08 09:00:00')),
      /* 11 unknown_user                      */ pg_temp.e('sales', 'insert', s3, jsonb_build_object('waiter_id', w1, 'user_id', u9, 'total_quantity', 1, 'total_amount', 100, 'total_cost', 40,
                                                    'total_profit', 60, 'payment_method', 'cash', 'is_settled', 0, 'is_reversed', 0, 'created_at', '2026-12-08 09:00:00', 'updated_at', '2026-12-08 09:00:00')),
      /* 12 unknown_sale                      */ pg_temp.e('sale_items', 'insert', l1, jsonb_build_object('sale_id', s9, 'item_id', i9, 'item_name', 'X', 'item_type', 'ready_made', 'quantity', 1,
                                                    'unit_price', 100, 'unit_cost', 40, 'line_total', 100, 'line_cost', 40, 'created_at', '2026-12-08 09:00:00', 'updated_at', '2026-12-08 09:00:00')),
      /* 13 unknown_item (sale s1 exists)     */ pg_temp.e('sale_items', 'insert', l2, jsonb_build_object('sale_id', s1, 'item_id', i9, 'item_name', 'X', 'item_type', 'ready_made', 'quantity', 1,
                                                    'unit_price', 100, 'unit_cost', 40, 'line_total', 100, 'line_cost', 40, 'created_at', '2026-12-08 09:00:00', 'updated_at', '2026-12-08 09:00:00')),
      /* 14 unknown_material                  */ pg_temp.e('raw_material_purchases', 'insert', p1, jsonb_build_object('raw_material_id', m9, 'quantity', 1, 'unit_cost', 100, 'total_cost', 100,
                                                    'purchase_date', '2026-12-08 09:00:00', 'created_at', '2026-12-08 09:00:00', 'updated_at', '2026-12-08 09:00:00')),
      /* 15 month_closed (purchase in Nov)    */ pg_temp.e('raw_material_purchases', 'insert', p1, jsonb_build_object('raw_material_id', m1, 'quantity', 1, 'unit_cost', 100, 'total_cost', 100,
                                                    'purchase_date', '2026-11-10 09:00:00', 'created_at', '2026-12-08 09:00:00', 'updated_at', '2026-12-08 09:00:00')),
      /* 16 reversal_window_expired           */ pg_temp.e('sales', 'update', s1, jsonb_build_object('waiter_id', w1, 'user_id', u1, 'total_quantity', 1, 'total_amount', 2500, 'total_cost', 1000,
                                                    'total_profit', 1500, 'payment_method', 'cash', 'is_settled', 0, 'is_reversed', 1, 'reversed_at', '2026-12-10 08:00:00',
                                                    'created_at', sale_ts, 'updated_at', '2026-12-10 08:00:00')),
      /* 17 invalid_password_hash             */ pg_temp.e('users', 'insert', au, jsonb_build_object('username', 'plain28', 'password_hash', 'secret123', 'full_name', 'P', 'role', 'staff',
                                                    'is_active', 1, 'created_at', '2026-12-08 09:00:00', 'updated_at', '2026-12-08 09:00:00')),
      /* 18 password_change_not_allowed (tie) */ pg_temp.e('users', 'update', u1, jsonb_build_object('username', 'owner28', 'password_hash', pg_temp.h('b'), 'full_name', 'Owner', 'role', 'admin',
                                                    'is_active', 1, 'created_at', '2026-12-08 07:00:00', 'updated_at', '2026-12-08 07:00:00')),
      /* 19 not_implemented                   */ pg_temp.e('raw_material_closing_audit', 'insert', '92800000-0000-4000-8000-0000000000a1', jsonb_build_object('closing_id', cl,
                                                    'created_at', '2026-12-08 09:00:00', 'updated_at', '2026-12-08 09:00:00')),
      /* 20 GOOD                              */ pg_temp.e('expenses', 'insert', x3, jsonb_build_object('category', 'Power', 'amount', 700, 'expense_date', '2026-12-08 09:45:00',
                                                    'created_at', '2026-12-08 09:45:00', 'updated_at', '2026-12-08 09:45:00')));
    -- queue_id = 1000 + position
    SELECT jsonb_agg(x.value || jsonb_build_object('queue_id', 1000 + (x.ordinality - 1)::int) ORDER BY x.ordinality)
      INTO ents FROM jsonb_array_elements(ents) WITH ORDINALITY AS x;

    res := pg_temp.push(r1, a1, ents);
    IF NOT (res->>'ok')::boolean THEN RAISE EXCEPTION 'the batch itself was refused: %', res; END IF;
    IF (res->>'count')::int <> 21 OR (res->>'errors')::int <> 20 THEN RAISE EXCEPTION 'expected count 21 / errors 20: %', res - 'results'; END IF;
    IF jsonb_array_length(res->'results') <> 21 THEN RAISE EXCEPTION 'one result per entry expected'; END IF;

    PERFORM pg_temp.chk(res,  0, 'invalid_entry',                  ents->0);
    PERFORM pg_temp.chk(res,  1, 'invalid_entry',                  ents->1);
    PERFORM pg_temp.chk(res,  2, 'invalid_entry',                  ents->2);
    PERFORM pg_temp.chk(res,  3, 'invalid_entry',                  ents->3);
    PERFORM pg_temp.chk(res,  4, 'invalid_entry',                  ents->4);
    PERFORM pg_temp.chk(res,  5, 'invalid_value',                  ents->5);
    PERFORM pg_temp.chk(res,  6, 'invalid_value',                  ents->6);
    PERFORM pg_temp.chk(res,  7, 'id_belongs_to_other_restaurant', ents->7);
    PERFORM pg_temp.chk(res,  8, 'unique_conflict',                ents->8);
    PERFORM pg_temp.chk(res,  9, 'unknown_category',               ents->9);
    PERFORM pg_temp.chk(res, 10, 'unknown_waiter',                 ents->10);
    PERFORM pg_temp.chk(res, 11, 'unknown_user',                   ents->11);
    PERFORM pg_temp.chk(res, 12, 'unknown_sale',                   ents->12);
    PERFORM pg_temp.chk(res, 13, 'unknown_item',                   ents->13);
    PERFORM pg_temp.chk(res, 14, 'unknown_material',               ents->14);
    PERFORM pg_temp.chk(res, 15, 'month_closed',                   ents->15);
    PERFORM pg_temp.chk(res, 16, 'reversal_window_expired',        ents->16);
    PERFORM pg_temp.chk(res, 17, 'invalid_password_hash',          ents->17);
    PERFORM pg_temp.chk(res, 18, 'password_change_not_allowed',    ents->18);
    PERFORM pg_temp.chk(res, 19, 'not_implemented',                ents->19);

    -- messages for the invalid_entry shapes say what is wrong (the client shows them)
    IF res->'results'->0->>'message' NOT ILIKE '%table%' OR res->'results'->1->>'message' NOT ILIKE '%operation%'
       OR res->'results'->2->>'message' NOT ILIKE '%UUID%' OR res->'results'->3->>'message' NOT ILIKE '%match%'
       OR res->'results'->4->>'message' NOT ILIKE '%restaurant_id%' THEN
        RAISE EXCEPTION 'invalid_entry messages are not specific: %', (SELECT jsonb_agg(x->>'message') FROM jsonb_array_elements(res->'results') x LIMIT 5);
    END IF;
    -- a hash is never echoed back
    IF res->'results'->17->>'message' LIKE '%secret123%' THEN RAISE EXCEPTION 'the password hash value was echoed'; END IF;

    -- the good entry in the middle of the failures is applied and logged; nothing else is written
    IF res->'results'->20->>'status' <> 'applied' OR (res->'results'->20->>'seq') IS NULL THEN RAISE EXCEPTION 'the good entry: %', res->'results'->20; END IF;
    IF pg_temp.total_rows() - rows0 <> 1 THEN RAISE EXCEPTION 'errors wrote rows: % new rows instead of 1', pg_temp.total_rows() - rows0; END IF;
    IF (SELECT count(*) FROM change_log) - log0 <> 1 THEN RAISE EXCEPTION 'errors were logged'; END IF;
    -- the entries that could change a stored row left it alone
    IF (SELECT is_reversed FROM sales WHERE id = s1::uuid) THEN RAISE EXCEPTION 'the late reversal was stored'; END IF;
    IF (SELECT password_hash FROM users WHERE id = u1::uuid) <> pg_temp.h('a') THEN RAISE EXCEPTION 'the password hash changed'; END IF;
    IF (SELECT restaurant_id FROM expenses WHERE id = xo::uuid) <> r2::uuid OR (SELECT amount FROM expenses WHERE id = xo::uuid) <> 900 THEN
        RAISE EXCEPTION 'the other restaurant''s expense was touched';
    END IF;

    -- WHOLE-BATCH ERRORS: ok = false, a code and a message, nothing written
    rows0 := pg_temp.total_rows(); log0 := (SELECT count(*) FROM change_log);
    res := push_changes('[]'::jsonb);
    IF (res->>'ok')::boolean OR res->>'error' <> 'invalid_batch' OR length(coalesce(res->>'message', '')) < 8 THEN RAISE EXCEPTION 'invalid_batch: %', res; END IF;
    res := push_changes(jsonb_build_object('restaurant_id', 'nope', 'device_id', a1, 'entries', '[]'::jsonb));
    IF (res->>'ok')::boolean OR res->>'error' <> 'invalid_restaurant_id' OR length(coalesce(res->>'message', '')) < 8 THEN RAISE EXCEPTION 'invalid_restaurant_id: %', res; END IF;
    res := push_changes(jsonb_build_object('restaurant_id', r1, 'device_id', 42, 'entries', '[]'::jsonb));
    IF (res->>'ok')::boolean OR res->>'error' <> 'invalid_device_id' OR length(coalesce(res->>'message', '')) < 8 THEN RAISE EXCEPTION 'invalid_device_id: %', res; END IF;
    res := push_changes(jsonb_build_object('restaurant_id', r1, 'device_id', a1, 'entries', 'x'::text));
    IF (res->>'ok')::boolean OR res->>'error' <> 'invalid_entries' OR length(coalesce(res->>'message', '')) < 8 THEN RAISE EXCEPTION 'invalid_entries: %', res; END IF;
    res := push_changes(jsonb_build_object('restaurant_id', r1, 'device_id', a1,
                'entries', (SELECT jsonb_agg('{}'::jsonb) FROM generate_series(1, 1001))));
    IF (res->>'ok')::boolean OR res->>'error' <> 'batch_too_large' OR res->>'message' NOT LIKE '%1000%' THEN RAISE EXCEPTION 'batch_too_large: %', left(res::text, 300); END IF;
    res := pg_temp.push(r2, a1, '[]'::jsonb);      -- device a1 belongs to restaurant 1
    IF (res->>'ok')::boolean OR res->>'error' <> 'device_belongs_to_other_restaurant' OR length(coalesce(res->>'message', '')) < 8 THEN
        RAISE EXCEPTION 'device_belongs_to_other_restaurant: %', res;
    END IF;
    IF pg_temp.total_rows() <> rows0 OR (SELECT count(*) FROM change_log) <> log0 THEN RAISE EXCEPTION 'a refused batch wrote something'; END IF;
END $$;

DO $$ BEGIN RAISE NOTICE '028_rule_errors_test: all checks passed'; END $$;
ROLLBACK;
