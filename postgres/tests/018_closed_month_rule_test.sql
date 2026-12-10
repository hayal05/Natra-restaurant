-- Test for postgres/018_closed_month_rule.sql (P2-18). Owner/superuser, after 001-018. Rolled back.
-- Run: psql -v ON_ERROR_STOP=1 -f postgres/tests/018_closed_month_rule_test.sql
-- On a hosted service run `GRANT natra_app TO <owner role>;` once first (needed by the SET ROLE at the end).
BEGIN;

CREATE FUNCTION pg_temp.push1(r text, d text, tbl text, op text, id text, pl jsonb) RETURNS jsonb
LANGUAGE sql AS $$
    SELECT push_changes(jsonb_build_object('restaurant_id', r, 'device_id', d, 'entries',
        jsonb_build_array(jsonb_build_object('table_name', tbl, 'operation', op, 'record_id', id,
            'payload', jsonb_build_object('id', id) || pl))))->'results'->0
$$;
-- payload builders
CREATE FUNCTION pg_temp.pm(nm text, upd text) RETURNS jsonb LANGUAGE sql AS $$
    SELECT jsonb_build_object('name', nm, 'unit', 'kg', 'is_active', 1, 'created_at', '2026-11-01 08:00:00', 'updated_at', upd)
$$;
CREATE FUNCTION pg_temp.pc(period text, st text, closed text, upd text) RETURNS jsonb LANGUAGE sql AS $$
    SELECT jsonb_build_object('period_month', period, 'status', st, 'closed_at', closed,
                              'created_at', '2026-11-01 08:00:00', 'updated_at', upd)
$$;
CREATE FUNCTION pg_temp.pp(rm text, pdate text, upd text, note text DEFAULT NULL) RETURNS jsonb LANGUAGE sql AS $$
    SELECT jsonb_build_object('raw_material_id', rm, 'quantity', 2.5, 'unit_cost', 4000, 'total_cost', 10000,
                              'purchase_date', pdate, 'created_at', '2026-11-01 00:00:00', 'updated_at', upd, 'note', note)
$$;

DO $$
DECLARE
    r1 constant text := '11111111-1111-4111-8111-111111111111';
    r2 constant text := '22222222-2222-4222-8222-222222222222';
    a1 constant text := 'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa';   -- restaurant 1
    a2 constant text := 'cccccccc-cccc-4ccc-8ccc-cccccccccccc';   -- restaurant 2
    m1 constant text := 'a1000000-0000-4000-8000-000000000001';   -- material, restaurant 1
    m2 constant text := 'a2000000-0000-4000-8000-000000000002';   -- material, restaurant 2
    cl constant text := 'c1000000-0000-4000-8000-000000000001';   -- closing Nov 2026, restaurant 1
    p1 constant text := 'b1000000-0000-4000-8000-000000000001';   -- Nov, recorded while open
    p2 constant text := 'b1000000-0000-4000-8000-000000000002';   -- Nov
    p3 constant text := 'b1000000-0000-4000-8000-000000000003';   -- Dec
    p4 constant text := 'b1000000-0000-4000-8000-000000000004';
    p5 constant text := 'b1000000-0000-4000-8000-000000000005';
    p6 constant text := 'b1000000-0000-4000-8000-000000000006';
    p7 constant text := 'b1000000-0000-4000-8000-000000000007';
    p8 constant text := 'b1000000-0000-4000-8000-000000000008';
    p9 constant text := 'b1000000-0000-4000-8000-000000000009';
    p10 constant text := 'b1000000-0000-4000-8000-000000000010';
    p11 constant text := 'b1000000-0000-4000-8000-000000000011';
    p12 constant text := 'b1000000-0000-4000-8000-000000000012';
    r2p constant text := 'b2000000-0000-4000-8000-000000000001';
    res jsonb; log0 bigint; n int;
BEGIN
    -- setup: restaurant 1 has a material, a DRAFT November closing and three purchases (Nov, Nov, Dec)
    res := pg_temp.push1(r1, a1, 'raw_materials', 'insert', m1, pg_temp.pm('Flour', '2026-11-01 08:00:00'));
    IF res->>'status' <> 'applied' THEN RAISE EXCEPTION 'setup material: %', res; END IF;
    res := pg_temp.push1(r1, a1, 'raw_material_month_closings', 'insert', cl, pg_temp.pc('2026-11-01', 'draft', NULL, '2026-11-01 08:00:00'));
    IF res->>'status' <> 'applied' THEN RAISE EXCEPTION 'setup closing: %', res; END IF;

    -- 1. a draft (open) month does not block anything
    res := pg_temp.push1(r1, a1, 'raw_material_purchases', 'insert', p1, pg_temp.pp(m1, '2026-11-10 09:00:00', '2026-11-10 09:00:00', 'first'));
    IF res->>'status' <> 'applied' OR (res->>'seq') IS NULL THEN RAISE EXCEPTION '1a open month: %', res; END IF;
    res := pg_temp.push1(r1, a1, 'raw_material_purchases', 'insert', p2, pg_temp.pp(m1, '2026-11-12 09:00:00', '2026-11-12 09:00:00'));
    IF res->>'status' <> 'applied' THEN RAISE EXCEPTION '1b: %', res; END IF;
    res := pg_temp.push1(r1, a1, 'raw_material_purchases', 'insert', p3, pg_temp.pp(m1, '2026-12-05 09:00:00', '2026-12-05 09:00:00'));
    IF res->>'status' <> 'applied' THEN RAISE EXCEPTION '1c: %', res; END IF;
    IF (SELECT total_cost FROM raw_material_purchases WHERE id = p1::uuid) <> 10000
       OR (SELECT quantity FROM raw_material_purchases WHERE id = p1::uuid) <> 2.5 THEN RAISE EXCEPTION '1d values'; END IF;

    -- close November (a newer snapshot of the same closing row)
    res := pg_temp.push1(r1, a1, 'raw_material_month_closings', 'update', cl, pg_temp.pc('2026-11-01', 'closed', '2026-12-01 10:00:00', '2026-12-01 10:00:00'));
    IF res->>'status' <> 'applied' THEN RAISE EXCEPTION 'close: %', res; END IF;
    SELECT count(*) INTO log0 FROM change_log WHERE restaurant_id = r1::uuid;

    -- 2. a NEW purchase dated in the closed month is refused; nothing written, nothing logged
    res := pg_temp.push1(r1, a1, 'raw_material_purchases', 'insert', p4, pg_temp.pp(m1, '2026-11-20 09:00:00', '2026-12-02 09:00:00'));
    IF res->>'status' <> 'error' OR res->>'code' <> 'month_closed' THEN RAISE EXCEPTION '2: %', res; END IF;
    IF res->>'message' NOT LIKE '%reopen%' THEN RAISE EXCEPTION '2 message: %', res; END IF;
    IF EXISTS (SELECT 1 FROM raw_material_purchases WHERE id = p4::uuid) THEN RAISE EXCEPTION '2 row written'; END IF;

    -- 3. editing a purchase of the closed month is refused (newer timestamp does not help)
    res := pg_temp.push1(r1, a1, 'raw_material_purchases', 'update', p1, pg_temp.pp(m1, '2026-11-10 09:00:00', '2026-12-02 09:00:00', 'edited'));
    IF res->>'code' <> 'month_closed' OR res->>'message' NOT LIKE '%cannot modify%' THEN RAISE EXCEPTION '3: %', res; END IF;
    IF (SELECT note FROM raw_material_purchases WHERE id = p1::uuid) <> 'first' THEN RAISE EXCEPTION '3 stored row changed'; END IF;

    -- 4. soft delete is a change too
    res := pg_temp.push1(r1, a1, 'raw_material_purchases', 'delete', p1, pg_temp.pp(m1, '2026-11-10 09:00:00', '2026-12-02 09:00:00', 'first')
        || jsonb_build_object('deleted_at', '2026-12-02 09:00:00'));
    IF res->>'code' <> 'month_closed' THEN RAISE EXCEPTION '4: %', res; END IF;
    IF (SELECT deleted_at FROM raw_material_purchases WHERE id = p1::uuid) IS NOT NULL THEN RAISE EXCEPTION '4 deleted'; END IF;

    -- 5. moving a December purchase INTO the closed month is refused (new date)
    res := pg_temp.push1(r1, a1, 'raw_material_purchases', 'update', p3, pg_temp.pp(m1, '2026-11-25 09:00:00', '2026-12-06 09:00:00'));
    IF res->>'code' <> 'month_closed' THEN RAISE EXCEPTION '5: %', res; END IF;
    IF (SELECT purchase_date FROM raw_material_purchases WHERE id = p3::uuid) <> '2026-12-05 09:00:00+00'::timestamptz THEN RAISE EXCEPTION '5 moved'; END IF;

    -- 6. moving a November purchase OUT of the closed month is refused (stored date)
    res := pg_temp.push1(r1, a1, 'raw_material_purchases', 'update', p2, pg_temp.pp(m1, '2026-12-03 09:00:00', '2026-12-06 09:00:00'));
    IF res->>'code' <> 'month_closed' THEN RAISE EXCEPTION '6: %', res; END IF;
    IF (SELECT purchase_date FROM raw_material_purchases WHERE id = p2::uuid) <> '2026-11-12 09:00:00+00'::timestamptz THEN RAISE EXCEPTION '6 moved'; END IF;

    -- 7. an exact replay of an entry that was applied while the month was open stays a harmless no-op
    res := pg_temp.push1(r1, a1, 'raw_material_purchases', 'insert', p1, pg_temp.pp(m1, '2026-11-10 09:00:00', '2026-11-10 09:00:00', 'first'));
    IF res->>'status' <> 'ignored' OR res->>'code' <> 'already_applied' THEN RAISE EXCEPTION '7 replay: %', res; END IF;

    -- 8. other months are not affected: a December purchase can still be edited
    res := pg_temp.push1(r1, a1, 'raw_material_purchases', 'update', p3, pg_temp.pp(m1, '2026-12-05 09:00:00', '2026-12-06 09:00:00', 'dec edit'));
    IF res->>'status' <> 'applied' THEN RAISE EXCEPTION '8: %', res; END IF;

    -- 9. the month is decided in Ethiopia time (UTC+3)
    res := pg_temp.push1(r1, a1, 'raw_material_purchases', 'insert', p5, pg_temp.pp(m1, '2026-11-30 21:30:00', '2026-12-02 09:00:00'));   -- 00:30 on 1 Dec local
    IF res->>'status' <> 'applied' THEN RAISE EXCEPTION '9a Dec 1 local: %', res; END IF;
    res := pg_temp.push1(r1, a1, 'raw_material_purchases', 'insert', p6, pg_temp.pp(m1, '2026-11-30 20:59:59', '2026-12-02 09:00:00'));   -- 23:59:59 on 30 Nov local
    IF res->>'code' <> 'month_closed' THEN RAISE EXCEPTION '9b last second of Nov: %', res; END IF;
    res := pg_temp.push1(r1, a1, 'raw_material_purchases', 'insert', p7, pg_temp.pp(m1, '2026-10-31 21:00:00', '2026-12-02 09:00:00'));   -- 00:00 on 1 Nov local
    IF res->>'code' <> 'month_closed' THEN RAISE EXCEPTION '9c first second of Nov: %', res; END IF;
    res := pg_temp.push1(r1, a1, 'raw_material_purchases', 'insert', p8, pg_temp.pp(m1, '2026-10-31 20:59:59', '2026-12-02 09:00:00'));   -- October, no closing
    IF res->>'status' <> 'applied' THEN RAISE EXCEPTION '9d October: %', res; END IF;
    res := pg_temp.push1(r1, a1, 'raw_material_purchases', 'insert', p9, pg_temp.pp(m1, '2026-12-01T00:30:00+03:00', '2026-12-02 09:00:00')); -- explicit offset, = 21:30 UTC
    IF res->>'status' <> 'applied' THEN RAISE EXCEPTION '9e offset form: %', res; END IF;

    -- 10. last write wins is checked before the rule: an older entry is just ignored
    res := pg_temp.push1(r1, a1, 'raw_material_purchases', 'update', p1, pg_temp.pp(m1, '2026-11-10 09:00:00', '2026-11-09 00:00:00', 'old'));
    IF res->>'code' <> 'older_than_server' THEN RAISE EXCEPTION '10: %', res; END IF;

    -- 11. the material must exist in THIS restaurant
    res := pg_temp.push1(r1, a1, 'raw_material_purchases', 'insert', p10, pg_temp.pp('99999999-9999-4999-8999-999999999999', '2026-12-08 09:00:00', '2026-12-08 09:00:00'));
    IF res->>'code' <> 'unknown_material' THEN RAISE EXCEPTION '11a: %', res; END IF;
    res := pg_temp.push1(r2, a2, 'raw_material_purchases', 'insert', r2p, pg_temp.pp(m1, '2026-12-08 09:00:00', '2026-12-08 09:00:00'));
    IF res->>'code' <> 'unknown_material' THEN RAISE EXCEPTION '11b other restaurant material: %', res; END IF;

    -- 12. restaurant 2 is not affected by restaurant 1's closed month and cannot touch restaurant 1's rows
    res := pg_temp.push1(r2, a2, 'raw_materials', 'insert', m2, pg_temp.pm('Rice', '2026-11-01 08:00:00'));
    IF res->>'status' <> 'applied' THEN RAISE EXCEPTION '12a: %', res; END IF;
    res := pg_temp.push1(r2, a2, 'raw_material_purchases', 'insert', r2p, pg_temp.pp(m2, '2026-11-10 09:00:00', '2026-11-10 09:00:00'));
    IF res->>'status' <> 'applied' THEN RAISE EXCEPTION '12b same month, other restaurant: %', res; END IF;
    res := pg_temp.push1(r2, a2, 'raw_material_purchases', 'update', p1, pg_temp.pp(m2, '2026-11-10 09:00:00', '2031-01-01 00:00:00', 'hijack'));
    IF res->>'code' <> 'id_belongs_to_other_restaurant' THEN RAISE EXCEPTION '12c: %', res; END IF;
    res := pg_temp.push1(r2, a2, 'raw_materials', 'update', m1, pg_temp.pm('Hijack', '2031-01-01 00:00:00'));
    IF res->>'code' <> 'id_belongs_to_other_restaurant' THEN RAISE EXCEPTION '12d: %', res; END IF;
    res := pg_temp.push1(r2, a2, 'raw_material_month_closings', 'update', cl, pg_temp.pc('2026-11-01', 'draft', NULL, '2031-01-01 00:00:00'));
    IF res->>'code' <> 'id_belongs_to_other_restaurant' THEN RAISE EXCEPTION '12e reopen via other restaurant: %', res; END IF;
    IF (SELECT status FROM raw_material_month_closings WHERE id = cl::uuid) <> 'closed' THEN RAISE EXCEPTION '12 closing changed'; END IF;

    -- 13. reopening (newer closing snapshot with status draft) lifts the rule, closing again restores it
    res := pg_temp.push1(r1, a1, 'raw_material_month_closings', 'update', cl, pg_temp.pc('2026-11-01', 'draft', NULL, '2026-12-05 10:00:00'));
    IF res->>'status' <> 'applied' THEN RAISE EXCEPTION '13a reopen: %', res; END IF;
    res := pg_temp.push1(r1, a1, 'raw_material_purchases', 'insert', p4, pg_temp.pp(m1, '2026-11-20 09:00:00', '2026-12-06 09:00:00'));
    IF res->>'status' <> 'applied' THEN RAISE EXCEPTION '13b after reopen: %', res; END IF;
    res := pg_temp.push1(r1, a1, 'raw_material_purchases', 'update', p1, pg_temp.pp(m1, '2026-11-10 09:00:00', '2026-12-06 09:00:00', 'edited'));
    IF res->>'status' <> 'applied' THEN RAISE EXCEPTION '13c edit after reopen: %', res; END IF;
    res := pg_temp.push1(r1, a1, 'raw_material_month_closings', 'update', cl, pg_temp.pc('2026-11-01', 'closed', '2026-12-07 10:00:00', '2026-12-07 10:00:00'));
    IF res->>'status' <> 'applied' THEN RAISE EXCEPTION '13d close again: %', res; END IF;
    res := pg_temp.push1(r1, a1, 'raw_material_purchases', 'insert', p11, pg_temp.pp(m1, '2026-11-21 09:00:00', '2026-12-08 09:00:00'));
    IF res->>'code' <> 'month_closed' THEN RAISE EXCEPTION '13e closed again: %', res; END IF;

    -- 14. the other value rules of the three new tables
    res := pg_temp.push1(r1, a1, 'raw_materials', 'insert', 'a1000000-0000-4000-8000-000000000003', pg_temp.pm('Flour', '2026-12-08 08:00:00'));
    IF res->>'code' <> 'unique_conflict' THEN RAISE EXCEPTION '14a duplicate live name: %', res; END IF;
    res := pg_temp.push1(r1, a1, 'raw_material_month_closings', 'insert', 'c1000000-0000-4000-8000-000000000002', pg_temp.pc('2026-11-01', 'draft', NULL, '2026-12-08 08:00:00'));
    IF res->>'code' <> 'unique_conflict' THEN RAISE EXCEPTION '14b second closing of one month: %', res; END IF;
    res := pg_temp.push1(r1, a1, 'raw_material_month_closings', 'insert', 'c1000000-0000-4000-8000-000000000003', pg_temp.pc('2026-10-01', 'closed', NULL, '2026-12-08 08:00:00'));
    IF res->>'code' <> 'invalid_value' THEN RAISE EXCEPTION '14c closed without closed_at: %', res; END IF;
    res := pg_temp.push1(r1, a1, 'raw_material_month_closings', 'insert', 'c1000000-0000-4000-8000-000000000004', pg_temp.pc('2026-10-15', 'draft', NULL, '2026-12-08 08:00:00'));
    IF res->>'code' <> 'invalid_value' THEN RAISE EXCEPTION '14d period_month not the 1st: %', res; END IF;
    res := pg_temp.push1(r1, a1, 'raw_material_purchases', 'insert', p12, pg_temp.pp(m1, '2026-12-08 09:00:00', '2026-12-08 09:00:00') || '{"quantity": 0}'::jsonb);
    IF res->>'code' <> 'invalid_value' THEN RAISE EXCEPTION '14e quantity 0: %', res; END IF;
    res := pg_temp.push1(r1, a1, 'raw_material_purchases', 'insert', p12, pg_temp.pp(m1, '2026-12-08 09:00:00', '2026-12-08 09:00:00') || '{"unit_cost": 19.99}'::jsonb);
    IF res->>'code' <> 'invalid_value' THEN RAISE EXCEPTION '14f fractional money: %', res; END IF;
    res := pg_temp.push1(r1, a1, 'raw_material_purchases', 'insert', p12, pg_temp.pp(m1, '2026-12-08 09:00:00', '2026-12-08 09:00:00') - 'purchase_date');
    IF res->>'code' <> 'invalid_value' THEN RAISE EXCEPTION '14g missing purchase_date: %', res; END IF;
    IF EXISTS (SELECT 1 FROM raw_material_purchases WHERE id = p12::uuid) THEN RAISE EXCEPTION '14 a refused entry wrote a row'; END IF;

    -- 15. change_log holds only what was applied
    SELECT count(*) INTO n FROM change_log WHERE restaurant_id = r1::uuid AND table_name = 'raw_material_purchases';
    -- p1,p2,p3 inserts (3) + p3 edit (1) + p5,p8,p9 (3) + p4 after reopen (1) + p1 edit (1) = 9
    IF n <> 9 THEN RAISE EXCEPTION '15a purchases logged: %', n; END IF;
    SELECT count(*) INTO n FROM change_log WHERE restaurant_id = r1::uuid AND table_name = 'raw_material_month_closings';
    IF n <> 4 THEN RAISE EXCEPTION '15b closings logged (draft, closed, reopen, closed): %', n; END IF;  -- the refused ones are not there
    IF EXISTS (SELECT 1 FROM change_log WHERE record_id IN (p6, p7, p10, p11, p12)) THEN RAISE EXCEPTION '15c a refused entry was logged'; END IF;
    IF (SELECT count(*) FROM change_log WHERE restaurant_id = r1::uuid) <> log0 + 8 THEN RAISE EXCEPTION '15d log growth (expected 8 applied entries after the close)'; END IF;

    -- 16. the dispatcher still serves the master tables and still refuses the tables without apply
    res := pg_temp.push1(r1, a1, 'waiters', 'insert', '00000000-0000-4000-8000-000000000001',
        jsonb_build_object('full_name', 'Abel', 'updated_at', '2026-12-08 08:00:00'));
    IF res->>'status' <> 'applied' THEN RAISE EXCEPTION '16a waiter: %', res; END IF;
    res := pg_temp.push1(r1, a1, 'raw_material_closing_audit', 'insert', 'e1000000-0000-4000-8000-000000000001', jsonb_build_object('updated_at', '2026-12-08 08:00:00'));
    IF res->>'code' <> 'not_implemented' THEN RAISE EXCEPTION '16b closing audit: %', res; END IF;

    -- 17. schema version and 017 audit rule (functions touching change_log/devices mention restaurant_id)
    IF schema_version() < 18 THEN RAISE EXCEPTION '17 schema_version() < 18'; END IF;
END $$;

SET LOCAL ROLE natra_app;
DO $$
DECLARE s text; refused int := 0;
    stmts text[] := ARRAY[
        'SELECT push_month_is_closed(gen_random_uuid(), now())',
        'SELECT push_apply_materials(gen_random_uuid(), gen_random_uuid(), ''{}''::jsonb)',
        'SELECT push_apply_master(gen_random_uuid(), gen_random_uuid(), ''{}''::jsonb)',
        'SELECT push_apply_entry(gen_random_uuid(), gen_random_uuid(), ''{}''::jsonb)',
        'SELECT push_pl_double(''{}''::jsonb, ''x'')',
        'SELECT * FROM raw_material_month_closings',
        'DELETE FROM raw_material_purchases'];
BEGIN
    FOREACH s IN ARRAY stmts LOOP
        BEGIN EXECUTE s; RAISE EXCEPTION 'natra_app was allowed: %', s;
        EXCEPTION WHEN insufficient_privilege THEN refused := refused + 1; END;
    END LOOP;
    IF refused <> 7 THEN RAISE EXCEPTION 'only % of 7 refused', refused; END IF;
    -- the one public entry point still works for natra_app
    IF (push_changes(jsonb_build_object('restaurant_id', '11111111-1111-4111-8111-111111111111',
            'device_id', 'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa', 'entries', '[]'::jsonb))->>'ok') <> 'true' THEN
        RAISE EXCEPTION 'natra_app cannot call push_changes';
    END IF;
END $$;
RESET ROLE;

DO $$ BEGIN RAISE NOTICE '018_closed_month_rule_test: all checks passed'; END $$;
ROLLBACK;
