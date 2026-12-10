-- Test for postgres/020_reversal_rule.sql (P2-20). Owner/superuser, after 001-020. Rolled back.
-- Run: psql -v ON_ERROR_STOP=1 -f postgres/tests/020_reversal_rule_test.sql
-- On a hosted service run `GRANT natra_app TO <owner role>;` once first (needed by the SET ROLE at the end).
-- All timestamps are fixed: a pass also proves the rule never looks at the server clock.
BEGIN;

CREATE FUNCTION pg_temp.push1(r text, d text, tbl text, op text, id text, pl jsonb) RETURNS jsonb
LANGUAGE sql AS $$
    SELECT push_changes(jsonb_build_object('restaurant_id', r, 'device_id', d, 'entries',
        jsonb_build_array(jsonb_build_object('table_name', tbl, 'operation', op, 'record_id', id,
            'payload', jsonb_build_object('id', id) || pl))))->'results'->0
$$;
-- sale payload (created 2026-12-08 08:00:00): waiter, amount, settled, settled_at, reversed, reversed_at, updated_at
CREATE FUNCTION pg_temp.pg(w text, amt bigint, st int, sat text, rv int, rat text, upd text) RETURNS jsonb LANGUAGE sql AS $$
    SELECT jsonb_build_object('waiter_id', w, 'total_quantity', 2, 'total_amount', amt, 'total_cost', 2000,
                              'total_profit', amt - 2000, 'payment_method', 'cash', 'is_settled', st, 'settled_at', sat,
                              'is_reversed', rv, 'reversed_at', rat, 'created_at', '2026-12-08 08:00:00', 'updated_at', upd)
$$;
CREATE FUNCTION pg_temp.receivable(w text) RETURNS bigint LANGUAGE sql AS $$
    SELECT coalesce(sum(total_amount), 0)::bigint FROM sales
    WHERE waiter_id = w::uuid AND NOT is_settled AND NOT is_reversed AND deleted_at IS NULL
$$;

DO $$
DECLARE
    r1 constant text := '11111111-1111-4111-8111-111111111111';
    r2 constant text := '22222222-2222-4222-8222-222222222222';
    a1 constant text := 'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa';
    b1 constant text := 'bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb';
    a2 constant text := 'cccccccc-cccc-4ccc-8ccc-cccccccccccc';
    w  constant text := '00000000-0000-4000-8000-000000000001';
    s1 constant text := 'd1000000-0000-4000-8000-000000000001';
    s2 constant text := 'd1000000-0000-4000-8000-000000000002';
    s3 constant text := 'd1000000-0000-4000-8000-000000000003';
    s4 constant text := 'd1000000-0000-4000-8000-000000000004';
    s5 constant text := 'd1000000-0000-4000-8000-000000000005';
    s6 constant text := 'd1000000-0000-4000-8000-000000000006';
    s6b constant text := 'd1000000-0000-4000-8000-00000000006b';
    s7 constant text := 'd1000000-0000-4000-8000-000000000007';
    s8 constant text := 'd1000000-0000-4000-8000-000000000008';
    s9 constant text := 'd1000000-0000-4000-8000-000000000009';
    res jsonb; n int; lastlog jsonb;
BEGIN
    PERFORM push_changes(jsonb_build_object('restaurant_id', r1, 'device_id', b1, 'entries', '[]'::jsonb));
    res := pg_temp.push1(r1, a1, 'waiters', 'insert', w, jsonb_build_object('full_name', 'Abel', 'updated_at', '2026-12-08 07:00:00'));
    IF res->>'status' <> 'applied' THEN RAISE EXCEPTION 'setup waiter: %', res; END IF;

    -- 1. a reversal inside the window is applied and removes the sale from the receivable   [log: s1 insert, s1 reverse]
    res := pg_temp.push1(r1, a1, 'sales', 'insert', s1, pg_temp.pg(w, 5000, 0, NULL, 0, NULL, '2026-12-08 08:00:00'));
    IF res->>'status' <> 'applied' THEN RAISE EXCEPTION '1a: %', res; END IF;
    IF pg_temp.receivable(w) <> 5000 THEN RAISE EXCEPTION '1b receivable'; END IF;
    res := pg_temp.push1(r1, a1, 'sales', 'update', s1, pg_temp.pg(w, 5000, 0, NULL, 1, '2026-12-08 20:00:00', '2026-12-08 20:00:00'));   -- 12 h
    IF res->>'status' <> 'applied' OR (res->>'seq') IS NULL THEN RAISE EXCEPTION '1c reversal: %', res; END IF;
    IF pg_temp.receivable(w) <> 0 THEN RAISE EXCEPTION '1d receivable after reversal'; END IF;
    SELECT count(*) INTO n FROM change_log WHERE restaurant_id = r1::uuid;

    -- 2. reversed once: a second device reverses the same sale later -> no-op, first reversal kept
    res := pg_temp.push1(r1, b1, 'sales', 'update', s1, pg_temp.pg(w, 5000, 0, NULL, 1, '2026-12-08 21:00:00', '2026-12-08 21:00:00'));
    IF res->>'status' <> 'ignored' OR res->>'code' <> 'already_reversed' OR (res->>'seq') IS NOT NULL THEN RAISE EXCEPTION '2a: %', res; END IF;
    IF (SELECT reversed_at FROM sales WHERE id = s1::uuid) <> '2026-12-08 20:00:00+00'::timestamptz
       OR (SELECT updated_at FROM sales WHERE id = s1::uuid) <> '2026-12-08 20:00:00+00'::timestamptz THEN RAISE EXCEPTION '2b reversed_at moved'; END IF;
    IF (SELECT count(*) FROM change_log WHERE restaurant_id = r1::uuid) <> n THEN RAISE EXCEPTION '2c a no-op was logged'; END IF;
    res := pg_temp.push1(r1, b1, 'sales', 'update', s1, pg_temp.pg(w, 5000, 0, NULL, 1, '2026-12-08 21:00:00', '2026-12-08 21:00:00'));   -- retry
    IF res->>'code' <> 'already_reversed' THEN RAISE EXCEPTION '2d retry: %', res; END IF;
    res := pg_temp.push1(r1, a1, 'sales', 'update', s1, pg_temp.pg(w, 5000, 0, NULL, 1, '2026-12-08 20:00:00', '2026-12-08 20:00:00'));   -- replay
    IF res->>'status' <> 'ignored' OR res->>'code' <> 'already_applied' THEN RAISE EXCEPTION '2e replay: %', res; END IF;
    -- not window-checked again: the second reversal is 13 h after creation anyway, so also check one beyond the window
    res := pg_temp.push1(r1, b1, 'sales', 'update', s1, pg_temp.pg(w, 5000, 0, NULL, 1, '2026-12-12 09:00:00', '2026-12-12 09:00:00'));
    IF res->>'code' <> 'already_reversed' THEN RAISE EXCEPTION '2f late second reversal: %', res; END IF;

    -- 3. a reversal cannot be undone through sync
    res := pg_temp.push1(r1, b1, 'sales', 'update', s1, pg_temp.pg(w, 5000, 0, NULL, 0, NULL, '2026-12-10 09:00:00'));
    IF res->>'code' <> 'already_reversed' THEN RAISE EXCEPTION '3a: %', res; END IF;
    IF NOT (SELECT is_reversed FROM sales WHERE id = s1::uuid) THEN RAISE EXCEPTION '3b un-reversed'; END IF;

    -- 4. the window edge, measured from created_at 08:00:00 to the entry's reversed_at   [log: s2 insert, s2 reverse, s3 insert, s4 insert]
    res := pg_temp.push1(r1, a1, 'sales', 'insert', s2, pg_temp.pg(w, 100, 0, NULL, 0, NULL, '2026-12-08 08:00:00'));
    res := pg_temp.push1(r1, a1, 'sales', 'update', s2, pg_temp.pg(w, 100, 0, NULL, 1, '2026-12-09 07:59:59', '2026-12-09 07:59:59'));     -- 23:59:59
    IF res->>'status' <> 'applied' THEN RAISE EXCEPTION '4a 23:59:59 must pass: %', res; END IF;
    res := pg_temp.push1(r1, a1, 'sales', 'insert', s3, pg_temp.pg(w, 100, 0, NULL, 0, NULL, '2026-12-08 08:00:00'));
    res := pg_temp.push1(r1, a1, 'sales', 'update', s3, pg_temp.pg(w, 100, 0, NULL, 1, '2026-12-09 08:00:00', '2026-12-09 08:00:00'));     -- exactly 24:00:00
    IF res->>'status' <> 'error' OR res->>'code' <> 'reversal_window_expired' THEN RAISE EXCEPTION '4b exactly 24h: %', res; END IF;
    IF res->>'message' NOT LIKE '%24 hours%' THEN RAISE EXCEPTION '4b message: %', res; END IF;
    res := pg_temp.push1(r1, a1, 'sales', 'insert', s4, pg_temp.pg(w, 100, 0, NULL, 0, NULL, '2026-12-08 08:00:00'));
    res := pg_temp.push1(r1, a1, 'sales', 'update', s4, pg_temp.pg(w, 100, 0, NULL, 1, '2026-12-10 08:00:00', '2026-12-10 08:00:00'));     -- 2 days
    IF res->>'code' <> 'reversal_window_expired' THEN RAISE EXCEPTION '4c 2 days: %', res; END IF;
    IF (SELECT is_reversed FROM sales WHERE id = s3::uuid) OR (SELECT is_reversed FROM sales WHERE id = s4::uuid)
       OR (SELECT reversed_at FROM sales WHERE id = s3::uuid) IS NOT NULL THEN RAISE EXCEPTION '4d a refused reversal was stored'; END IF;
    IF pg_temp.receivable(w) <> 200 THEN RAISE EXCEPTION '4e receivable (s3 and s4 stay payable): %', pg_temp.receivable(w); END IF;

    -- 5. the window starts at the ORIGINAL created_at   [log: s5 insert]
    res := pg_temp.push1(r1, a1, 'sales', 'insert', s5, pg_temp.pg(w, 100, 0, NULL, 0, NULL, '2026-12-08 08:00:00'));
    res := pg_temp.push1(r1, a1, 'sales', 'update', s5, pg_temp.pg(w, 100, 0, NULL, 1, '2026-12-09 12:00:00', '2026-12-09 12:00:00')
        || jsonb_build_object('created_at', '2026-12-09 00:00:00'));                                   -- try to restart the clock
    IF res->>'code' <> 'invalid_value' OR res->>'message' NOT LIKE '%created_at%' THEN RAISE EXCEPTION '5a forged created_at: %', res; END IF;
    res := pg_temp.push1(r1, a1, 'sales', 'update', s5, pg_temp.pg(w, 100, 0, NULL, 1, '2026-12-09 12:00:00', '2026-12-09 12:00:00') - 'created_at');
    IF res->>'code' <> 'reversal_window_expired' THEN RAISE EXCEPTION '5b without created_at the stored one counts: %', res; END IF;
    IF (SELECT created_at FROM sales WHERE id = s5::uuid) <> '2026-12-08 08:00:00+00'::timestamptz OR (SELECT is_reversed FROM sales WHERE id = s5::uuid) THEN
        RAISE EXCEPTION '5c row changed'; END IF;

    -- 6. consistency; a sale pushed already reversed is window-checked too   [log: s6 insert]
    res := pg_temp.push1(r1, a1, 'sales', 'insert', s6b, pg_temp.pg(w, 100, 0, NULL, 1, NULL, '2026-12-08 08:00:00'));
    IF res->>'code' <> 'invalid_value' THEN RAISE EXCEPTION '6a reversed without reversed_at: %', res; END IF;
    res := pg_temp.push1(r1, a1, 'sales', 'insert', s6b, pg_temp.pg(w, 100, 0, NULL, 0, '2026-12-08 09:00:00', '2026-12-08 08:00:00'));
    IF res->>'code' <> 'invalid_value' THEN RAISE EXCEPTION '6b reversed_at without is_reversed: %', res; END IF;
    res := pg_temp.push1(r1, a1, 'sales', 'insert', s6b, pg_temp.pg(w, 100, 0, NULL, 1, '2026-12-10 09:00:00', '2026-12-10 09:00:00'));
    IF res->>'code' <> 'reversal_window_expired' THEN RAISE EXCEPTION '6c first push already reversed, too late: %', res; END IF;
    IF EXISTS (SELECT 1 FROM sales WHERE id = s6b::uuid) THEN RAISE EXCEPTION '6d refused sale was written'; END IF;
    res := pg_temp.push1(r1, a1, 'sales', 'insert', s6, pg_temp.pg(w, 100, 0, NULL, 1, '2026-12-08 09:00:00', '2026-12-08 09:00:00'));
    IF res->>'status' <> 'applied' THEN RAISE EXCEPTION '6e first push already reversed, inside window: %', res; END IF;

    -- 7. reversed on A, settled on B (B did not know about the reversal): both survive, log carries the merged row   [log: s7 insert, reverse, merge]
    res := pg_temp.push1(r1, a1, 'sales', 'insert', s7, pg_temp.pg(w, 700, 0, NULL, 0, NULL, '2026-12-08 08:00:00'));
    res := pg_temp.push1(r1, a1, 'sales', 'update', s7, pg_temp.pg(w, 700, 0, NULL, 1, '2026-12-08 10:00:00', '2026-12-08 10:00:00'));
    IF res->>'status' <> 'applied' THEN RAISE EXCEPTION '7a: %', res; END IF;
    res := pg_temp.push1(r1, b1, 'sales', 'update', s7, pg_temp.pg(w, 700, 1, '2026-12-08 12:00:00', 0, NULL, '2026-12-08 12:00:00'));
    IF res->>'status' <> 'applied' OR res->'log_payload' IS NOT NULL THEN RAISE EXCEPTION '7b: %', res; END IF;
    IF NOT (SELECT is_reversed AND is_settled FROM sales WHERE id = s7::uuid)
       OR (SELECT reversed_at FROM sales WHERE id = s7::uuid) <> '2026-12-08 10:00:00+00'::timestamptz
       OR (SELECT settled_at FROM sales WHERE id = s7::uuid) <> '2026-12-08 12:00:00+00'::timestamptz THEN RAISE EXCEPTION '7c stored row'; END IF;
    SELECT payload INTO lastlog FROM change_log WHERE restaurant_id = r1::uuid AND record_id = s7 ORDER BY seq DESC LIMIT 1;
    IF (lastlog->>'is_reversed')::int <> 1 OR (lastlog->>'reversed_at') NOT LIKE '2026-12-08 10:00:00%'
       OR (lastlog->>'is_settled')::int <> 1 OR (lastlog->>'settled_at') NOT LIKE '2026-12-08 12:00:00%' THEN
        RAISE EXCEPTION '7d logged payload is not the merged row: %', lastlog; END IF;

    -- 8. the other order, and a settled sale can still be reversed in time   [log: s8 insert, settle, reverse]
    res := pg_temp.push1(r1, a1, 'sales', 'insert', s8, pg_temp.pg(w, 800, 0, NULL, 0, NULL, '2026-12-08 08:00:00'));
    res := pg_temp.push1(r1, a1, 'sales', 'update', s8, pg_temp.pg(w, 800, 1, '2026-12-08 09:00:00', 0, NULL, '2026-12-08 09:00:00'));
    IF res->>'status' <> 'applied' THEN RAISE EXCEPTION '8a: %', res; END IF;
    res := pg_temp.push1(r1, a1, 'sales', 'update', s8, pg_temp.pg(w, 800, 1, '2026-12-08 09:00:00', 1, '2026-12-08 10:00:00', '2026-12-08 10:00:00'));
    IF res->>'status' <> 'applied' THEN RAISE EXCEPTION '8b reverse a settled sale: %', res; END IF;
    -- device B still thinks it is unreversed and re-settles: nothing to do
    res := pg_temp.push1(r1, b1, 'sales', 'update', s8, pg_temp.pg(w, 800, 1, '2026-12-08 15:00:00', 0, NULL, '2026-12-08 15:00:00'));
    IF res->>'code' <> 'already_settled' THEN RAISE EXCEPTION '8c: %', res; END IF;
    IF NOT (SELECT is_reversed FROM sales WHERE id = s8::uuid) THEN RAISE EXCEPTION '8d reversal lost'; END IF;

    -- 9. the 019 settlement rule still holds   [log: s9 insert, settle]
    res := pg_temp.push1(r1, a1, 'sales', 'insert', s9, pg_temp.pg(w, 900, 0, NULL, 0, NULL, '2026-12-08 08:00:00'));
    res := pg_temp.push1(r1, a1, 'sales', 'update', s9, pg_temp.pg(w, 900, 1, '2026-12-08 10:00:00', 0, NULL, '2026-12-08 10:00:00'));
    res := pg_temp.push1(r1, b1, 'sales', 'update', s9, pg_temp.pg(w, 900, 1, '2026-12-08 11:00:00', 0, NULL, '2026-12-08 11:00:00'));
    IF res->>'code' <> 'already_settled' THEN RAISE EXCEPTION '9: %', res; END IF;

    -- 10. restaurant 2 cannot reverse restaurant 1's sale
    res := pg_temp.push1(r2, a2, 'sales', 'update', s2, pg_temp.pg(w, 100, 0, NULL, 0, NULL, '2031-01-01 00:00:00'));
    IF res->>'code' <> 'id_belongs_to_other_restaurant' THEN RAISE EXCEPTION '10: %', res; END IF;

    -- 11. change_log holds exactly the applied sale entries:
    --     s1 2, s2 2, s3 1, s4 1, s5 1, s6 1, s7 3, s8 3, s9 2 = 16
    SELECT count(*) INTO n FROM change_log WHERE restaurant_id = r1::uuid AND table_name = 'sales';
    IF n <> 16 THEN RAISE EXCEPTION '11a sales logged: %', n; END IF;
    IF (SELECT count(*) FROM change_log WHERE restaurant_id = r2::uuid) <> 0 THEN RAISE EXCEPTION '11b restaurant 2 log'; END IF;

    IF schema_version() < 20 THEN RAISE EXCEPTION 'schema_version() < 20'; END IF;
END $$;

SET LOCAL ROLE natra_app;
DO $$
DECLARE s text; refused int := 0;
    stmts text[] := ARRAY[
        'SELECT push_apply_sales(gen_random_uuid(), gen_random_uuid(), ''{}''::jsonb)',
        'SELECT push_apply_entry(gen_random_uuid(), gen_random_uuid(), ''{}''::jsonb)',
        'SELECT * FROM sales',
        'UPDATE sales SET is_reversed = false'];
BEGIN
    FOREACH s IN ARRAY stmts LOOP
        BEGIN EXECUTE s; RAISE EXCEPTION 'natra_app was allowed: %', s;
        EXCEPTION WHEN insufficient_privilege THEN refused := refused + 1; END;
    END LOOP;
    IF refused <> 4 THEN RAISE EXCEPTION 'only % of 4 refused', refused; END IF;
    IF (push_changes(jsonb_build_object('restaurant_id', '11111111-1111-4111-8111-111111111111',
            'device_id', 'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa', 'entries', '[]'::jsonb))->>'ok') <> 'true' THEN
        RAISE EXCEPTION 'natra_app cannot call push_changes';
    END IF;
END $$;
RESET ROLE;

DO $$ BEGIN RAISE NOTICE '020_reversal_rule_test: all checks passed'; END $$;
ROLLBACK;
