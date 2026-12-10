-- Test for postgres/022_no_hard_deletes.sql (P2-22). Owner/superuser, after 001-022. Rolled back.
-- Run: psql -v ON_ERROR_STOP=1 -f postgres/tests/022_no_hard_deletes_test.sql
-- On a hosted service run `GRANT natra_app TO <owner role>;` once first (needed by the SET ROLE at the end).
BEGIN;

CREATE FUNCTION pg_temp.push1(r text, d text, tbl text, op text, id text, pl jsonb) RETURNS jsonb
LANGUAGE sql AS $$
    SELECT push_changes(jsonb_build_object('restaurant_id', r, 'device_id', d, 'entries',
        jsonb_build_array(jsonb_build_object('table_name', tbl, 'operation', op, 'record_id', id,
            'payload', jsonb_build_object('id', id) || pl))))->'results'->0
$$;

DO $$
DECLARE
    r1 constant text := '11111111-1111-4111-8111-111111111111';
    a1 constant text := 'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa';
    w  constant text := '00000000-0000-4000-8000-000000000001';
    it constant text := 'e0000000-0000-4000-8000-000000000001';
    s1 constant text := 'd1000000-0000-4000-8000-000000000001';
    l1 constant text := 'f1000000-0000-4000-8000-000000000001';
    x1 constant text := 'a5000000-0000-4000-8000-000000000001';
    t text; stmt text; blocked int := 0; res jsonb; n int;
BEGIN
    -- 1. every covered table has both triggers
    FOREACH t IN ARRAY ARRAY['waiters', 'categories', 'items', 'raw_materials', 'raw_material_purchases',
        'raw_material_month_closings', 'raw_material_month_closing_lines', 'raw_material_closing_audit',
        'expenses', 'users', 'sales', 'sale_items', 'settings'] LOOP
        IF NOT EXISTS (SELECT 1 FROM pg_trigger WHERE tgrelid = ('public.' || t)::regclass AND tgname = 'trg_no_hard_delete'
                       AND (tgtype & 1) = 1 AND (tgtype & 8) = 8) THEN RAISE EXCEPTION '1a % has no DELETE trigger', t; END IF;
        IF NOT EXISTS (SELECT 1 FROM pg_trigger WHERE tgrelid = ('public.' || t)::regclass AND tgname = 'trg_no_truncate'
                       AND (tgtype & 32) = 32) THEN RAISE EXCEPTION '1b % has no TRUNCATE trigger', t; END IF;
    END LOOP;

    -- 2. data through the normal path
    res := pg_temp.push1(r1, a1, 'waiters', 'insert', w, jsonb_build_object('full_name', 'Abel', 'updated_at', '2026-12-08 07:00:00'));
    IF res->>'status' <> 'applied' THEN RAISE EXCEPTION '2a: %', res; END IF;
    res := pg_temp.push1(r1, a1, 'items', 'insert', it, jsonb_build_object('name', 'Cola', 'type', 'ready_made',
        'purchase_cost', 1000, 'selling_price', 2500, 'updated_at', '2026-12-08 07:00:00'));
    IF res->>'status' <> 'applied' THEN RAISE EXCEPTION '2b: %', res; END IF;
    res := pg_temp.push1(r1, a1, 'sales', 'insert', s1, jsonb_build_object('waiter_id', w, 'total_quantity', 2,
        'total_amount', 5000, 'total_cost', 2000, 'total_profit', 3000, 'payment_method', 'cash', 'is_settled', 0,
        'is_reversed', 0, 'created_at', '2026-12-08 08:00:00', 'updated_at', '2026-12-08 08:00:00'));
    IF res->>'status' <> 'applied' THEN RAISE EXCEPTION '2c: %', res; END IF;
    res := pg_temp.push1(r1, a1, 'sale_items', 'insert', l1, jsonb_build_object('sale_id', s1, 'item_id', it,
        'item_name', 'Cola', 'item_type', 'ready_made', 'quantity', 2, 'unit_price', 2500, 'unit_cost', 1000,
        'line_total', 5000, 'line_cost', 2000, 'created_at', '2026-12-08 08:00:00', 'updated_at', '2026-12-08 08:00:00'));
    IF res->>'status' <> 'applied' THEN RAISE EXCEPTION '2d: %', res; END IF;
    res := pg_temp.push1(r1, a1, 'expenses', 'insert', x1, jsonb_build_object('category', 'Rent', 'amount', 1500,
        'expense_date', '2026-12-08 10:00:00', 'updated_at', '2026-12-08 10:00:00'));
    IF res->>'status' <> 'applied' THEN RAISE EXCEPTION '2e: %', res; END IF;

    -- 3. DELETE is refused with 23000 on every table that holds a row, TRUNCATE on all of them; nothing is lost
    FOREACH stmt IN ARRAY ARRAY['DELETE FROM waiters', 'DELETE FROM items', 'DELETE FROM sales', 'DELETE FROM sale_items',
        'DELETE FROM expenses', 'DELETE FROM sales WHERE id = ''' || s1 || '''', 'TRUNCATE sales', 'TRUNCATE sale_items',
        'TRUNCATE waiters CASCADE', 'TRUNCATE raw_materials', 'TRUNCATE settings'] LOOP
        BEGIN
            EXECUTE stmt;
            RAISE EXCEPTION '3a was allowed: %', stmt;
        EXCEPTION WHEN integrity_constraint_violation OR feature_not_supported THEN blocked := blocked + 1;   -- 0A000: Postgres itself refuses TRUNCATE of an FK-referenced table
        END;
    END LOOP;
    IF blocked <> 11 THEN RAISE EXCEPTION '3b only % of 11 blocked', blocked; END IF;
    IF (SELECT count(*) FROM sales WHERE id = s1::uuid) <> 1 OR (SELECT count(*) FROM sale_items WHERE id = l1::uuid) <> 1
       OR (SELECT count(*) FROM waiters WHERE id = w::uuid) <> 1 OR (SELECT count(*) FROM expenses WHERE id = x1::uuid) <> 1 THEN
        RAISE EXCEPTION '3c a row disappeared';
    END IF;

    -- 4. the sync way of removing keeps the row: a `delete` entry marks deleted_at
    res := pg_temp.push1(r1, a1, 'expenses', 'delete', x1, jsonb_build_object('category', 'Rent', 'amount', 1500,
        'expense_date', '2026-12-08 10:00:00', 'updated_at', '2026-12-09 10:00:00', 'deleted_at', '2026-12-09 10:00:00'));
    IF res->>'status' <> 'applied' THEN RAISE EXCEPTION '4a: %', res; END IF;
    IF (SELECT deleted_at FROM expenses WHERE id = x1::uuid) IS NULL THEN RAISE EXCEPTION '4b deleted_at not set'; END IF;
    UPDATE waiters SET full_name = 'Abel B' WHERE id = w::uuid;   -- normal UPDATE is not affected
    GET DIAGNOSTICS n = ROW_COUNT;
    IF n <> 1 THEN RAISE EXCEPTION '4c update affected % rows', n; END IF;

    -- 5. the tables that stay deletable
    IF EXISTS (SELECT 1 FROM pg_trigger WHERE tgname IN ('trg_no_hard_delete', 'trg_no_truncate')
               AND tgrelid IN ('public.change_log'::regclass, 'public.devices'::regclass, 'public.restaurants'::regclass)) THEN
        RAISE EXCEPTION '5a change_log/devices/restaurants must stay deletable';
    END IF;

    IF schema_version() < 22 THEN RAISE EXCEPTION 'schema_version() < 22'; END IF;
END $$;

SET LOCAL ROLE natra_app;
DO $$
DECLARE s text; refused int := 0;
BEGIN
    FOREACH s IN ARRAY ARRAY['DELETE FROM sales', 'TRUNCATE sales', 'SELECT forbid_hard_delete()'] LOOP
        BEGIN EXECUTE s; RAISE EXCEPTION 'natra_app was allowed: %', s;
        EXCEPTION WHEN insufficient_privilege THEN refused := refused + 1; END;
    END LOOP;
    IF refused <> 3 THEN RAISE EXCEPTION 'only % of 3 refused', refused; END IF;
END $$;
RESET ROLE;

DO $$ BEGIN RAISE NOTICE '022_no_hard_deletes_test: all checks passed'; END $$;
ROLLBACK;
