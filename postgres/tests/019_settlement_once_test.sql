-- Test for postgres/019_settlement_once.sql (P2-19). Owner/superuser, after 001-019. Rolled back.
-- Run: psql -v ON_ERROR_STOP=1 -f postgres/tests/019_settlement_once_test.sql
-- On a hosted service run `GRANT natra_app TO <owner role>;` once first (needed by the SET ROLE at the end).
BEGIN;

CREATE FUNCTION pg_temp.push1(r text, d text, tbl text, op text, id text, pl jsonb) RETURNS jsonb
LANGUAGE sql AS $$
    SELECT push_changes(jsonb_build_object('restaurant_id', r, 'device_id', d, 'entries',
        jsonb_build_array(jsonb_build_object('table_name', tbl, 'operation', op, 'record_id', id,
            'payload', jsonb_build_object('id', id) || pl))))->'results'->0
$$;
-- sale payload: waiter, amount, is_settled (0/1), settled_at, updated_at
CREATE FUNCTION pg_temp.ps(w text, amt bigint, st int, sat text, upd text) RETURNS jsonb LANGUAGE sql AS $$
    SELECT jsonb_build_object('waiter_id', w, 'total_quantity', 2, 'total_amount', amt, 'total_cost', 2000,
                              'total_profit', amt - 2000, 'payment_method', 'cash', 'is_settled', st, 'settled_at', sat,
                              'is_reversed', 0, 'created_at', '2026-12-08 08:00:00', 'updated_at', upd)
$$;
-- sale line payload
CREATE FUNCTION pg_temp.pl(sale text, item text, upd text) RETURNS jsonb LANGUAGE sql AS $$
    SELECT jsonb_build_object('sale_id', sale, 'item_id', item, 'item_name', 'Cola', 'item_type', 'ready_made',
                              'quantity', 2, 'unit_price', 2500, 'unit_cost', 1000, 'line_total', 5000, 'line_cost', 2000,
                              'created_at', '2026-12-08 08:00:00', 'updated_at', upd)
$$;
CREATE FUNCTION pg_temp.receivable(w text) RETURNS bigint LANGUAGE sql AS $$
    SELECT coalesce(sum(total_amount), 0)::bigint FROM sales
    WHERE waiter_id = w::uuid AND NOT is_settled AND NOT is_reversed AND deleted_at IS NULL
$$;

DO $$
DECLARE
    r1 constant text := '11111111-1111-4111-8111-111111111111';
    r2 constant text := '22222222-2222-4222-8222-222222222222';
    a1 constant text := 'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa';   -- device A, restaurant 1
    b1 constant text := 'bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb';   -- device B, restaurant 1
    a2 constant text := 'cccccccc-cccc-4ccc-8ccc-cccccccccccc';   -- restaurant 2
    w  constant text := '00000000-0000-4000-8000-000000000001';
    it constant text := '11000000-0000-4000-8000-000000000001';
    s1 constant text := 'd1000000-0000-4000-8000-000000000001';
    s2 constant text := 'd1000000-0000-4000-8000-000000000002';
    s3 constant text := 'd1000000-0000-4000-8000-000000000003';
    s4 constant text := 'd1000000-0000-4000-8000-000000000004';
    s5 constant text := 'd1000000-0000-4000-8000-000000000005';
    l1 constant text := 'e1000000-0000-4000-8000-000000000001';
    l2 constant text := 'e1000000-0000-4000-8000-000000000002';
    u1 constant text := 'f1000000-0000-4000-8000-000000000001';
    res jsonb; n int; lastlog jsonb;
BEGIN
    -- setup: a waiter and an item in restaurant 1, both devices known
    PERFORM push_changes(jsonb_build_object('restaurant_id', r1, 'device_id', b1, 'entries', '[]'::jsonb));
    res := pg_temp.push1(r1, a1, 'waiters', 'insert', w, jsonb_build_object('full_name', 'Abel', 'updated_at', '2026-12-08 07:00:00'));
    IF res->>'status' <> 'applied' THEN RAISE EXCEPTION 'setup waiter: %', res; END IF;
    res := pg_temp.push1(r1, a1, 'items', 'insert', it, jsonb_build_object('name', 'Cola', 'type', 'ready_made',
        'purchase_cost', 1000, 'selling_price', 2500, 'updated_at', '2026-12-08 07:00:00'));
    IF res->>'status' <> 'applied' THEN RAISE EXCEPTION 'setup item: %', res; END IF;

    -- 1. sales and their lines apply; the receivable is the sum of the unsettled ones
    res := pg_temp.push1(r1, a1, 'sales', 'insert', s1, pg_temp.ps(w, 5000, 0, NULL, '2026-12-08 08:00:00'));
    IF res->>'status' <> 'applied' THEN RAISE EXCEPTION '1a sale: %', res; END IF;
    res := pg_temp.push1(r1, a1, 'sale_items', 'insert', l1, pg_temp.pl(s1, it, '2026-12-08 08:00:00'));
    IF res->>'status' <> 'applied' THEN RAISE EXCEPTION '1b line: %', res; END IF;
    res := pg_temp.push1(r1, a1, 'sales', 'insert', s2, pg_temp.ps(w, 3000, 0, NULL, '2026-12-08 08:00:00'));
    IF res->>'status' <> 'applied' THEN RAISE EXCEPTION '1c: %', res; END IF;
    IF pg_temp.receivable(w) <> 8000 THEN RAISE EXCEPTION '1d receivable %', pg_temp.receivable(w); END IF;
    IF (SELECT total_profit FROM sales WHERE id = s1::uuid) <> 3000 OR (SELECT unit_cost FROM sale_items WHERE id = l1::uuid) <> 1000
       THEN RAISE EXCEPTION '1e values'; END IF;

    -- 2. device A settles S1: applied, receivable drops by that sale
    res := pg_temp.push1(r1, a1, 'sales', 'update', s1, pg_temp.ps(w, 5000, 1, '2026-12-08 10:00:00', '2026-12-08 10:00:00'));
    IF res->>'status' <> 'applied' OR (res->>'seq') IS NULL THEN RAISE EXCEPTION '2a settle: %', res; END IF;
    IF pg_temp.receivable(w) <> 3000 THEN RAISE EXCEPTION '2b receivable %', pg_temp.receivable(w); END IF;
    SELECT count(*) INTO n FROM change_log WHERE restaurant_id = r1::uuid;

    -- 3. device B settled the same sale offline, later clock, arrives second: a no-op, first settlement kept
    res := pg_temp.push1(r1, b1, 'sales', 'update', s1, pg_temp.ps(w, 5000, 1, '2026-12-08 11:00:00', '2026-12-08 11:00:00'));
    IF res->>'status' <> 'ignored' OR res->>'code' <> 'already_settled' OR (res->>'seq') IS NOT NULL THEN RAISE EXCEPTION '3a: %', res; END IF;
    IF (SELECT settled_at FROM sales WHERE id = s1::uuid) <> '2026-12-08 10:00:00+00'::timestamptz
       OR (SELECT updated_at FROM sales WHERE id = s1::uuid) <> '2026-12-08 10:00:00+00'::timestamptz THEN RAISE EXCEPTION '3b settlement moved'; END IF;
    IF (SELECT count(*) FROM change_log WHERE restaurant_id = r1::uuid) <> n THEN RAISE EXCEPTION '3c a no-op was logged'; END IF;
    IF pg_temp.receivable(w) <> 3000 THEN RAISE EXCEPTION '3d receivable reduced twice'; END IF;

    -- 4. the same entry again (retry) and the very first settle entry again (replay)
    res := pg_temp.push1(r1, b1, 'sales', 'update', s1, pg_temp.ps(w, 5000, 1, '2026-12-08 11:00:00', '2026-12-08 11:00:00'));
    IF res->>'code' <> 'already_settled' THEN RAISE EXCEPTION '4a retry: %', res; END IF;
    res := pg_temp.push1(r1, a1, 'sales', 'update', s1, pg_temp.ps(w, 5000, 1, '2026-12-08 10:00:00', '2026-12-08 10:00:00'));
    IF res->>'status' <> 'ignored' OR res->>'code' <> 'already_applied' THEN RAISE EXCEPTION '4b replay: %', res; END IF;

    -- 5. the first one to ARRIVE wins, not the earliest clock: B settles S2 at 12:00, then A's settle arrives with an
    --    earlier settled_at (08:30) but a newer updated_at (13:00)
    res := pg_temp.push1(r1, b1, 'sales', 'update', s2, pg_temp.ps(w, 3000, 1, '2026-12-08 12:00:00', '2026-12-08 12:00:00'));
    IF res->>'status' <> 'applied' THEN RAISE EXCEPTION '5a: %', res; END IF;
    res := pg_temp.push1(r1, a1, 'sales', 'update', s2, pg_temp.ps(w, 3000, 1, '2026-12-08 08:30:00', '2026-12-08 13:00:00'));
    IF res->>'code' <> 'already_settled' THEN RAISE EXCEPTION '5b: %', res; END IF;
    res := pg_temp.push1(r1, a1, 'sales', 'update', s2, pg_temp.ps(w, 3000, 1, '2026-12-08 08:30:00', '2026-12-08 08:30:00'));   -- and an OLD entry
    IF res->>'code' <> 'older_than_server' THEN RAISE EXCEPTION '5c: %', res; END IF;
    IF (SELECT settled_at FROM sales WHERE id = s2::uuid) <> '2026-12-08 12:00:00+00'::timestamptz THEN RAISE EXCEPTION '5d settled_at moved'; END IF;
    IF pg_temp.receivable(w) <> 0 THEN RAISE EXCEPTION '5e receivable %', pg_temp.receivable(w); END IF;

    -- 6. a settlement cannot be undone through sync
    res := pg_temp.push1(r1, b1, 'sales', 'update', s1, pg_temp.ps(w, 5000, 0, NULL, '2026-12-09 09:00:00'));
    IF res->>'code' <> 'already_settled' THEN RAISE EXCEPTION '6a unsettle: %', res; END IF;
    IF NOT (SELECT is_settled FROM sales WHERE id = s1::uuid) THEN RAISE EXCEPTION '6b unsettled'; END IF;

    -- 7. settlement and a concurrent reversal: the reversal is applied, the first settled_at is kept, and the
    --    change_log carries the merged row (what the server stores), not the pushed one
    res := pg_temp.push1(r1, a1, 'sales', 'insert', s3, pg_temp.ps(w, 4000, 0, NULL, '2026-12-08 08:00:00'));
    IF res->>'status' <> 'applied' THEN RAISE EXCEPTION '7a: %', res; END IF;
    res := pg_temp.push1(r1, a1, 'sales', 'update', s3, pg_temp.ps(w, 4000, 1, '2026-12-08 10:00:00', '2026-12-08 10:00:00'));
    IF res->>'status' <> 'applied' THEN RAISE EXCEPTION '7b: %', res; END IF;
    res := pg_temp.push1(r1, b1, 'sales', 'update', s3, pg_temp.ps(w, 4000, 1, '2026-12-08 11:00:00', '2026-12-08 11:30:00')
        || jsonb_build_object('is_reversed', 1, 'reversed_at', '2026-12-08 11:30:00'));
    IF res->>'status' <> 'applied' OR res->'log_payload' IS NOT NULL THEN RAISE EXCEPTION '7c: %', res; END IF;
    IF NOT (SELECT is_reversed FROM sales WHERE id = s3::uuid)
       OR (SELECT settled_at FROM sales WHERE id = s3::uuid) <> '2026-12-08 10:00:00+00'::timestamptz
       OR (SELECT updated_at FROM sales WHERE id = s3::uuid) <> '2026-12-08 11:30:00+00'::timestamptz THEN RAISE EXCEPTION '7d stored row'; END IF;
    SELECT payload INTO lastlog FROM change_log WHERE restaurant_id = r1::uuid AND record_id = s3 ORDER BY seq DESC LIMIT 1;
    IF (lastlog->>'settled_at') NOT LIKE '2026-12-08 10:00:00%' OR (lastlog->>'is_settled')::int <> 1 OR (lastlog->>'is_reversed')::int <> 1 THEN
        RAISE EXCEPTION '7e logged payload is not the merged row: %', lastlog; END IF;
    IF (SELECT device_id FROM change_log WHERE seq = (SELECT max(seq) FROM change_log)) <> b1::uuid THEN RAISE EXCEPTION '7f log device'; END IF;

    -- 8. consistency of the settlement fields
    res := pg_temp.push1(r1, a1, 'sales', 'insert', s5, pg_temp.ps(w, 100, 1, NULL, '2026-12-08 08:00:00'));
    IF res->>'code' <> 'invalid_value' THEN RAISE EXCEPTION '8a settled without settled_at: %', res; END IF;
    res := pg_temp.push1(r1, a1, 'sales', 'insert', s5, pg_temp.ps(w, 100, 0, '2026-12-08 09:00:00', '2026-12-08 08:00:00'));
    IF res->>'code' <> 'invalid_value' THEN RAISE EXCEPTION '8b settled_at on unsettled: %', res; END IF;
    IF EXISTS (SELECT 1 FROM sales WHERE id = s5::uuid) THEN RAISE EXCEPTION '8 a refused sale was written'; END IF;

    -- 9. references must exist in THIS restaurant
    res := pg_temp.push1(r1, a1, 'sales', 'insert', s5, pg_temp.ps('99999999-9999-4999-8999-999999999999', 100, 0, NULL, '2026-12-08 08:00:00'));
    IF res->>'code' <> 'unknown_waiter' THEN RAISE EXCEPTION '9a: %', res; END IF;
    res := pg_temp.push1(r1, a1, 'sales', 'insert', s5, pg_temp.ps(w, 100, 0, NULL, '2026-12-08 08:00:00')
        || jsonb_build_object('user_id', u1));
    IF res->>'code' <> 'unknown_user' THEN RAISE EXCEPTION '9b: %', res; END IF;
    INSERT INTO users (id, restaurant_id, username, password_hash, full_name)       -- the apply for users does not exist yet
    VALUES (u1::uuid, r1::uuid, 'cashier', '$2b$12$hash', 'Cashier');
    res := pg_temp.push1(r1, a1, 'sales', 'insert', s4, pg_temp.ps(w, 100, 0, NULL, '2026-12-08 08:00:00')
        || jsonb_build_object('user_id', u1));
    IF res->>'status' <> 'applied' THEN RAISE EXCEPTION '9c known user: %', res; END IF;
    res := pg_temp.push1(r1, a1, 'sale_items', 'insert', l2, pg_temp.pl('99999999-9999-4999-8999-999999999999', it, '2026-12-08 08:00:00'));
    IF res->>'code' <> 'unknown_sale' THEN RAISE EXCEPTION '9d: %', res; END IF;
    res := pg_temp.push1(r1, a1, 'sale_items', 'insert', l2, pg_temp.pl(s1, '99999999-9999-4999-8999-999999999999', '2026-12-08 08:00:00'));
    IF res->>'code' <> 'unknown_item' THEN RAISE EXCEPTION '9e: %', res; END IF;
    res := pg_temp.push1(r1, a1, 'sale_items', 'insert', l2, pg_temp.pl(s1, it, '2026-12-08 08:00:00') || '{"quantity": 0}'::jsonb);
    IF res->>'code' <> 'invalid_value' THEN RAISE EXCEPTION '9f quantity 0: %', res; END IF;
    res := pg_temp.push1(r1, a1, 'sale_items', 'insert', l1, pg_temp.pl(s1, it, '2026-12-08 08:00:00'));
    IF res->>'code' <> 'already_applied' THEN RAISE EXCEPTION '9g line replay: %', res; END IF;

    -- 10. restaurant 2 cannot settle, overwrite or reference restaurant 1's rows
    res := pg_temp.push1(r2, a2, 'sales', 'update', s3, pg_temp.ps(w, 1, 1, '2031-01-01 00:00:00', '2031-01-01 00:00:00'));
    IF res->>'code' <> 'id_belongs_to_other_restaurant' THEN RAISE EXCEPTION '10a: %', res; END IF;
    res := pg_temp.push1(r2, a2, 'sale_items', 'update', l1, pg_temp.pl(s1, it, '2031-01-01 00:00:00'));
    IF res->>'code' <> 'id_belongs_to_other_restaurant' THEN RAISE EXCEPTION '10b: %', res; END IF;
    res := pg_temp.push1(r2, a2, 'sales', 'insert', 'd2000000-0000-4000-8000-000000000001', pg_temp.ps(w, 1, 0, NULL, '2026-12-08 08:00:00'));
    IF res->>'code' <> 'unknown_waiter' THEN RAISE EXCEPTION '10c waiter of another restaurant: %', res; END IF;
    IF (SELECT total_amount FROM sales WHERE id = s3::uuid) <> 4000 THEN RAISE EXCEPTION '10 row changed'; END IF;

    -- 11. change_log: only applied entries (4 inserts s1,s2,s3,s4; settles of s1,s2,s3; the merged s3) = 8 sale rows, 1 line
    SELECT count(*) INTO n FROM change_log WHERE restaurant_id = r1::uuid AND table_name = 'sales';
    IF n <> 8 THEN RAISE EXCEPTION '11a sales logged: %', n; END IF;
    SELECT count(*) INTO n FROM change_log WHERE restaurant_id = r1::uuid AND table_name = 'sale_items';
    IF n <> 1 THEN RAISE EXCEPTION '11b lines logged: %', n; END IF;
    IF (SELECT count(*) FROM change_log WHERE restaurant_id = r2::uuid) <> 0 THEN RAISE EXCEPTION '11c restaurant 2 log'; END IF;

    -- 12. dispatcher: other groups still work / still refused
    res := pg_temp.push1(r1, a1, 'raw_materials', 'insert', 'a1000000-0000-4000-8000-000000000001',
        jsonb_build_object('name', 'Flour', 'unit', 'kg', 'updated_at', '2026-12-08 08:00:00'));
    IF res->>'status' <> 'applied' THEN RAISE EXCEPTION '12a materials: %', res; END IF;
    res := pg_temp.push1(r1, a1, 'raw_material_closing_audit', 'insert', 'e2000000-0000-4000-8000-000000000001', jsonb_build_object('updated_at', '2026-12-08 08:00:00'));
    IF res->>'code' <> 'not_implemented' THEN RAISE EXCEPTION '12b closing audit: %', res; END IF;

    IF schema_version() < 19 THEN RAISE EXCEPTION 'schema_version() < 19'; END IF;
END $$;

SET LOCAL ROLE natra_app;
DO $$
DECLARE s text; refused int := 0;
    stmts text[] := ARRAY[
        'SELECT push_apply_sales(gen_random_uuid(), gen_random_uuid(), ''{}''::jsonb)',
        'SELECT push_apply_entry(gen_random_uuid(), gen_random_uuid(), ''{}''::jsonb)',
        'SELECT push_row_restaurant(''sales'', gen_random_uuid())',
        'SELECT * FROM sales',
        'UPDATE sales SET is_settled = false',
        'DELETE FROM sale_items'];
BEGIN
    FOREACH s IN ARRAY stmts LOOP
        BEGIN EXECUTE s; RAISE EXCEPTION 'natra_app was allowed: %', s;
        EXCEPTION WHEN insufficient_privilege THEN refused := refused + 1; END;
    END LOOP;
    IF refused <> 6 THEN RAISE EXCEPTION 'only % of 6 refused', refused; END IF;
    IF (push_changes(jsonb_build_object('restaurant_id', '11111111-1111-4111-8111-111111111111',
            'device_id', 'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa', 'entries', '[]'::jsonb))->>'ok') <> 'true' THEN
        RAISE EXCEPTION 'natra_app cannot call push_changes';
    END IF;
END $$;
RESET ROLE;

DO $$ BEGIN RAISE NOTICE '019_settlement_once_test: all checks passed'; END $$;
ROLLBACK;
