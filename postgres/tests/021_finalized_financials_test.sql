-- Test for postgres/021_finalized_financials.sql (P2-21). Owner/superuser, after 001-021. Rolled back.
-- Run: psql -v ON_ERROR_STOP=1 -f postgres/tests/021_finalized_financials_test.sql
-- On a hosted service run `GRANT natra_app TO <owner role>;` once first (needed by the SET ROLE at the end).
-- All timestamps are fixed: a pass also proves the rule never looks at the server clock.
-- November 2026 is the month that gets closed. Every entry goes through pg_temp.p(), which records its status in
-- a temp table, so the end of the test can prove that exactly the `applied` entries (and no refused one) were logged.
BEGIN;

CREATE TEMP TABLE tally (r text, status text);

CREATE FUNCTION pg_temp.push1(r text, d text, tbl text, op text, id text, pl jsonb) RETURNS jsonb
LANGUAGE sql AS $$
    SELECT push_changes(jsonb_build_object('restaurant_id', r, 'device_id', d, 'entries',
        jsonb_build_array(jsonb_build_object('table_name', tbl, 'operation', op, 'record_id', id,
            'payload', jsonb_build_object('id', id) || pl))))->'results'->0
$$;
CREATE FUNCTION pg_temp.p(r text, d text, tbl text, op text, id text, pl jsonb) RETURNS jsonb
LANGUAGE plpgsql AS $$
DECLARE res jsonb;
BEGIN
    res := pg_temp.push1(r, d, tbl, op, id, pl);
    INSERT INTO tally VALUES (r, res->>'status');
    RETURN res;
END $$;
-- expectation helper: status, code (NULL = do not check), label. `applied` must carry a seq, anything else must not.
CREATE FUNCTION pg_temp.chk(res jsonb, st text, code text, lbl text) RETURNS void LANGUAGE plpgsql AS $$
BEGIN
    IF res->>'status' IS DISTINCT FROM st OR (code IS NOT NULL AND res->>'code' IS DISTINCT FROM code) THEN
        RAISE EXCEPTION '% : expected % / %, got %', lbl, st, code, res;
    END IF;
    IF (st = 'applied') <> ((res->>'seq') IS NOT NULL) THEN
        RAISE EXCEPTION '% : seq presence is wrong: %', lbl, res;
    END IF;
END $$;

-- simple sale: waiter fixed, cost 2000, unsettled, not reversed
CREATE FUNCTION pg_temp.s(amt bigint, cr text, upd text) RETURNS jsonb LANGUAGE sql AS $$
    SELECT jsonb_build_object('waiter_id', '00000000-0000-4000-8000-000000000001', 'total_quantity', 2,
                              'total_amount', amt, 'total_cost', 2000, 'total_profit', amt - 2000,
                              'payment_method', 'cash', 'is_settled', 0, 'is_reversed', 0,
                              'created_at', cr, 'updated_at', upd)
$$;
-- sale line of the fixed item
CREATE FUNCTION pg_temp.l(sale text, tot bigint, cr text, upd text) RETURNS jsonb LANGUAGE sql AS $$
    SELECT jsonb_build_object('sale_id', sale, 'item_id', 'e0000000-0000-4000-8000-000000000001', 'item_name', 'Cola',
                              'item_type', 'ready_made', 'quantity', 2, 'unit_price', tot / 2, 'unit_cost', 1000,
                              'line_total', tot, 'line_cost', 2000, 'created_at', cr, 'updated_at', upd)
$$;
-- expense
CREATE FUNCTION pg_temp.x(cat text, amt numeric, dt text, upd text) RETURNS jsonb LANGUAGE sql AS $$
    SELECT jsonb_build_object('category', cat, 'description', 'test', 'amount', amt, 'expense_date', dt,
                              'created_at', '2026-11-01 00:00:00', 'updated_at', upd)
$$;
CREATE FUNCTION pg_temp.pc(period text, st text, closed text, upd text) RETURNS jsonb LANGUAGE sql AS $$
    SELECT jsonb_build_object('period_month', period, 'status', st, 'closed_at', closed,
                              'created_at', '2026-11-01 08:00:00', 'updated_at', upd)
$$;

DO $$
DECLARE
    r1 constant text := '11111111-1111-4111-8111-111111111111';
    r2 constant text := '22222222-2222-4222-8222-222222222222';
    a1 constant text := 'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa';
    a2 constant text := 'cccccccc-cccc-4ccc-8ccc-cccccccccccc';
    bd constant text := 'bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb';   -- a second device of restaurant 1
    w  constant text := '00000000-0000-4000-8000-000000000001';
    it constant text := 'e0000000-0000-4000-8000-000000000001';
    cl constant text := 'c1000000-0000-4000-8000-000000000001';
    n1 constant text := 'd1000000-0000-4000-8000-000000000001';   -- Nov sale, will be settled after the close
    n2 constant text := 'd1000000-0000-4000-8000-000000000002';   -- Nov sale
    n3 constant text := 'd1000000-0000-4000-8000-000000000003';   -- Nov sale
    n4 constant text := 'd1000000-0000-4000-8000-000000000004';   -- first pushed after the close
    n5 constant text := 'd1000000-0000-4000-8000-000000000005';   -- Nov sale, replayed after the close
    n6 constant text := 'd1000000-0000-4000-8000-000000000006';   -- Nov sale reversed BEFORE the close
    n7 constant text := 'd1000000-0000-4000-8000-000000000007';   -- Nov sale, late reversal
    d1 constant text := 'd2000000-0000-4000-8000-000000000001';   -- Dec sale (open month)
    b1 constant text := 'd3000000-0000-4000-8000-000000000001';
    b2 constant text := 'd3000000-0000-4000-8000-000000000002';
    b3 constant text := 'd3000000-0000-4000-8000-000000000003';
    b4 constant text := 'd3000000-0000-4000-8000-000000000004';
    l1 constant text := 'f1000000-0000-4000-8000-000000000001';   -- line of n1 (pushed before the close)
    l2 constant text := 'f1000000-0000-4000-8000-000000000002';
    l3 constant text := 'f1000000-0000-4000-8000-000000000003';   -- line of d1
    x1 constant text := 'a5000000-0000-4000-8000-000000000001';   -- Nov expense
    x2 constant text := 'a5000000-0000-4000-8000-000000000002';   -- Nov expense
    x3 constant text := 'a5000000-0000-4000-8000-000000000003';   -- first pushed after the close
    y1 constant text := 'a6000000-0000-4000-8000-000000000001';   -- Dec expense
    y2 constant text := 'a6000000-0000-4000-8000-000000000002';
    z1 constant text := 'a7000000-0000-4000-8000-000000000001';   -- restaurant 2
    res jsonb; n int; n_log int; lastlog jsonb;
BEGIN
    PERFORM push_changes(jsonb_build_object('restaurant_id', r1, 'device_id', a1, 'entries', '[]'::jsonb));

    -- 0. setup, month still open: waiter, item, closing draft, six Nov sales, a line, two Nov expenses, a Dec sale and expense
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'waiters', 'insert', w, jsonb_build_object('full_name', 'Abel', 'updated_at', '2026-11-01 07:00:00')), 'applied', NULL, '0 waiter');
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'items', 'insert', it, jsonb_build_object('name', 'Cola', 'type', 'ready_made',
        'purchase_cost', 1000, 'selling_price', 2500, 'updated_at', '2026-11-01 07:00:00')), 'applied', NULL, '0 item');
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'raw_material_month_closings', 'insert', cl, pg_temp.pc('2026-11-01', 'draft', NULL, '2026-11-01 08:00:00')), 'applied', NULL, '0 closing');
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'sales', 'insert', n1, pg_temp.s(5000, '2026-11-10 08:00:00', '2026-11-10 08:00:00')), 'applied', NULL, '0 n1');
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'sales', 'insert', n2, pg_temp.s(3000, '2026-11-11 08:00:00', '2026-11-11 08:00:00')), 'applied', NULL, '0 n2');
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'sales', 'insert', n3, pg_temp.s(2000, '2026-11-12 08:00:00', '2026-11-12 08:00:00')), 'applied', NULL, '0 n3');
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'sales', 'insert', n5, pg_temp.s(1000, '2026-11-15 08:00:00', '2026-11-15 08:00:00')), 'applied', NULL, '0 n5');
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'sales', 'insert', n6, pg_temp.s(4000, '2026-11-14 08:00:00', '2026-11-14 08:00:00')), 'applied', NULL, '0 n6');
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'sales', 'update', n6, pg_temp.s(4000, '2026-11-14 08:00:00', '2026-11-14 20:00:00')
        || '{"is_reversed": 1, "reversed_at": "2026-11-14 20:00:00"}'::jsonb), 'applied', NULL, '0 n6 reversed before the close');
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'sales', 'insert', n7, pg_temp.s(2500, '2026-11-16 08:00:00', '2026-11-16 08:00:00')), 'applied', NULL, '0 n7');
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'sale_items', 'insert', l1, pg_temp.l(n1, 5000, '2026-11-10 08:00:00', '2026-11-10 08:00:00')), 'applied', NULL, '0 l1');
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'expenses', 'insert', x1, pg_temp.x('Rent', 1500, '2026-11-12 10:00:00', '2026-11-12 10:00:00')), 'applied', NULL, '0 x1');
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'expenses', 'insert', x2, pg_temp.x('Power', 800, '2026-11-13 10:00:00', '2026-11-13 10:00:00')), 'applied', NULL, '0 x2');
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'sales', 'insert', d1, pg_temp.s(7000, '2026-12-02 08:00:00', '2026-12-02 08:00:00')), 'applied', NULL, '0 d1');
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'expenses', 'insert', y1, pg_temp.x('Water', 300, '2026-12-03 10:00:00', '2026-12-03 10:00:00')), 'applied', NULL, '0 y1');

    -- the month is closed
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'raw_material_month_closings', 'update', cl, pg_temp.pc('2026-11-01', 'closed', '2026-12-01 10:00:00', '2026-12-01 10:00:00')), 'applied', NULL, '0 close');
    SELECT count(*) INTO n_log FROM change_log WHERE restaurant_id = r1::uuid;

    -- 1. a sale that is not stored yet, with a created_at in the closed month, is refused (first push)   [no log]
    res := pg_temp.p(r1, a1, 'sales', 'insert', n4, pg_temp.s(1000, '2026-11-20 08:00:00', '2026-11-20 08:00:00'));
    PERFORM pg_temp.chk(res, 'error', 'month_closed', '1a');
    IF EXISTS (SELECT 1 FROM sales WHERE id = n4::uuid) THEN RAISE EXCEPTION '1b refused sale was stored'; END IF;

    -- 2. every financial change of a stored closed-month sale is refused, the sale stays as it was
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'sales', 'update', n1, pg_temp.s(6000, '2026-11-10 08:00:00', '2026-12-02 08:00:00')), 'error', 'month_closed', '2a total_amount');
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'sales', 'update', n1, pg_temp.s(5000, '2026-11-10 08:00:00', '2026-12-02 08:00:00') || '{"total_cost": 2500, "total_profit": 2500}'::jsonb), 'error', 'month_closed', '2b total_cost');
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'sales', 'update', n1, pg_temp.s(5000, '2026-11-10 08:00:00', '2026-12-02 08:00:00') || '{"total_profit": 2900}'::jsonb), 'error', 'month_closed', '2c total_profit only');
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'sales', 'update', n2, pg_temp.s(3000, '2026-11-11 08:00:00', '2026-11-11 20:00:00')
        || '{"is_reversed": 1, "reversed_at": "2026-11-11 20:00:00"}'::jsonb), 'error', 'month_closed', '2d reversal inside the 24 h window');
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'sales', 'update', n3, pg_temp.s(2000, '2026-11-12 08:00:00', '2026-12-02 08:00:00')
        || '{"deleted_at": "2026-12-02 08:00:00"}'::jsonb), 'error', 'month_closed', '2e soft delete (update)');
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'sales', 'delete', n3, pg_temp.s(2000, '2026-11-12 08:00:00', '2026-12-02 08:00:00')
        || '{"deleted_at": "2026-12-02 08:00:00"}'::jsonb), 'error', 'month_closed', '2f delete entry');
    IF (SELECT total_amount FROM sales WHERE id = n1::uuid) <> 5000 OR (SELECT total_cost FROM sales WHERE id = n1::uuid) <> 2000
       OR (SELECT total_profit FROM sales WHERE id = n1::uuid) <> 3000 THEN RAISE EXCEPTION '2g n1 changed'; END IF;
    IF (SELECT is_reversed FROM sales WHERE id = n2::uuid) THEN RAISE EXCEPTION '2h n2 reversed'; END IF;
    IF (SELECT deleted_at FROM sales WHERE id = n3::uuid) IS NOT NULL THEN RAISE EXCEPTION '2i n3 deleted'; END IF;

    -- 3. settlement and non-financial columns are still accepted in a closed month (as locally)
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'sales', 'update', n1, pg_temp.s(5000, '2026-11-10 08:00:00', '2026-12-02 09:00:00')
        || '{"is_settled": 1, "settled_at": "2026-12-02 09:00:00"}'::jsonb), 'applied', NULL, '3a settlement');
    IF NOT (SELECT is_settled FROM sales WHERE id = n1::uuid) THEN RAISE EXCEPTION '3b not settled'; END IF;
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'sales', 'update', n3, pg_temp.s(2000, '2026-11-12 08:00:00', '2026-12-02 09:00:00')
        || '{"note": "checked"}'::jsonb), 'applied', NULL, '3c note');
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'sales', 'update', n3, pg_temp.s(2000, '2026-11-12 08:00:00', '2026-12-02 10:00:00')
        || '{"note": "checked", "payment_method": "card", "total_quantity": 3}'::jsonb), 'applied', NULL, '3d payment method and quantity');

    -- 4. replays stay ignored after the close (never a permanent month_closed error)
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'sales', 'insert', n5, pg_temp.s(1000, '2026-11-15 08:00:00', '2026-11-15 08:00:00')), 'ignored', 'already_applied', '4a replay of a pre-close sale');
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'sales', 'update', n1, pg_temp.s(5000, '2026-11-10 08:00:00', '2026-12-02 09:00:00')
        || '{"is_settled": 1, "settled_at": "2026-12-02 09:00:00"}'::jsonb), 'ignored', 'already_applied', '4b replay of the settlement');

    -- 5. a kept reversal is not a "change": an entry from a device that never saw it still gets its settlement,
    --    merged with the reversal; one that only differs in reversed_at is `already_reversed`, not month_closed
    PERFORM pg_temp.chk(pg_temp.p(r1, bd, 'sales', 'update', n6, pg_temp.s(4000, '2026-11-14 08:00:00', '2026-12-02 10:00:00')
        || '{"is_settled": 1, "settled_at": "2026-12-02 10:00:00"}'::jsonb), 'applied', NULL, '5a settlement from a device that did not see the reversal');
    SELECT payload INTO lastlog FROM change_log WHERE restaurant_id = r1::uuid AND record_id = n6 ORDER BY seq DESC LIMIT 1;
    IF (lastlog->>'is_reversed')::int <> 1 OR (lastlog->>'is_settled')::int <> 1 THEN RAISE EXCEPTION '5b merged log row: %', lastlog; END IF;
    IF NOT (SELECT is_reversed AND is_settled AND reversed_at = '2026-11-14 20:00:00+00'::timestamptz FROM sales WHERE id = n6::uuid) THEN
        RAISE EXCEPTION '5c stored n6 is wrong';
    END IF;
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'sales', 'update', n6, pg_temp.s(4000, '2026-11-14 08:00:00', '2026-12-03 10:00:00')
        || '{"is_settled": 1, "settled_at": "2026-12-02 10:00:00", "is_reversed": 1, "reversed_at": "2026-11-14 22:00:00"}'::jsonb),
        'ignored', 'already_reversed', '5d other reversed_at');

    -- 6. precedence: last write wins, forged created_at, and the 020 window all answer before month_closed
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'sales', 'update', n1, pg_temp.s(7777, '2026-11-10 08:00:00', '2026-11-20 00:00:00')
        || '{"is_settled": 1, "settled_at": "2026-12-02 09:00:00"}'::jsonb), 'ignored', 'older_than_server', '6a older entry');
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'sales', 'update', n1, pg_temp.s(5000, '2026-12-02 08:00:00', '2026-12-03 08:00:00')
        || '{"is_settled": 1, "settled_at": "2026-12-02 09:00:00"}'::jsonb), 'error', 'invalid_value', '6b forged created_at');
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'sales', 'update', n7, pg_temp.s(2500, '2026-11-16 08:00:00', '2026-11-20 08:00:00')
        || '{"is_reversed": 1, "reversed_at": "2026-11-20 08:00:00"}'::jsonb), 'error', 'reversal_window_expired', '6c late reversal in a closed month');

    -- 7. lines of a closed-month sale are frozen as well; an exact replay is not refused
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'sale_items', 'update', l1, pg_temp.l(n1, 9000, '2026-11-10 08:00:00', '2026-12-02 08:00:00')), 'error', 'month_closed', '7a line_total');
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'sale_items', 'insert', l1, pg_temp.l(n1, 5000, '2026-11-10 08:00:00', '2026-11-10 08:00:00')), 'ignored', 'already_applied', '7b replay');
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'sale_items', 'insert', l2, pg_temp.l(n1, 1000, '2026-12-02 08:00:00', '2026-12-02 08:00:00')), 'error', 'month_closed', '7c new line on a closed sale');
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'sale_items', 'update', l1, pg_temp.l(n1, 5000, '2026-11-10 08:00:00', '2026-12-02 08:00:00') || '{"deleted_at": "2026-12-02 08:00:00"}'::jsonb), 'error', 'month_closed', '7d soft delete of a line');
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'sale_items', 'insert', l3, pg_temp.l(d1, 7000, '2026-12-02 08:00:00', '2026-12-02 08:00:00')), 'applied', NULL, '7e line of an open sale');
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'sale_items', 'update', l3, pg_temp.l(n1, 7000, '2026-12-02 08:00:00', '2026-12-03 08:00:00')), 'error', 'month_closed', '7f move into a closed sale');
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'sale_items', 'update', l1, pg_temp.l(d1, 5000, '2026-11-10 08:00:00', '2026-12-03 08:00:00')), 'error', 'month_closed', '7g move out of a closed sale');
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'sale_items', 'update', l3, pg_temp.l(d1, 8000, '2026-12-02 08:00:00', '2026-12-03 09:00:00')), 'applied', NULL, '7h edit in an open month');
    IF (SELECT line_total FROM sale_items WHERE id = l1::uuid) <> 5000 OR (SELECT sale_id FROM sale_items WHERE id = l1::uuid) <> n1::uuid
       OR (SELECT deleted_at FROM sale_items WHERE id = l1::uuid) IS NOT NULL THEN RAISE EXCEPTION '7i l1 changed'; END IF;
    IF (SELECT sale_id FROM sale_items WHERE id = l3::uuid) <> d1::uuid THEN RAISE EXCEPTION '7j l3 moved'; END IF;

    -- 8. open months keep working, and the month boundary is Ethiopia time (UTC + 3)
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'sales', 'update', d1, pg_temp.s(7500, '2026-12-02 08:00:00', '2026-12-04 08:00:00')), 'applied', NULL, '8a December amount');
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'sales', 'insert', b1, pg_temp.s(1000, '2026-11-30 21:00:00', '2026-11-30 21:00:00')), 'applied', NULL, '8b 2026-11-30 21:00:00 UTC is already December');
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'sales', 'insert', b2, pg_temp.s(1000, '2026-11-30 20:59:59', '2026-11-30 20:59:59')), 'error', 'month_closed', '8c 20:59:59 UTC is still November');
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'sales', 'insert', b3, pg_temp.s(1000, '2026-10-31 21:00:00', '2026-10-31 21:00:00')), 'error', 'month_closed', '8d 2026-10-31 21:00:00 UTC is already November');
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'sales', 'insert', b4, pg_temp.s(1000, '2026-10-31 20:59:59', '2026-10-31 20:59:59')), 'applied', NULL, '8e October has no closing');

    -- 9. expenses: applied in an open month, frozen in a closed one
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'expenses', 'update', y1, pg_temp.x('Water', 350, '2026-12-03 10:00:00', '2026-12-04 10:00:00')), 'applied', NULL, '9a December edit');
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'expenses', 'insert', y2, pg_temp.x('Gas', 900, '2026-12-05 10:00:00', '2026-12-05 10:00:00')), 'applied', NULL, '9b December insert');
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'expenses', 'insert', x3, pg_temp.x('Rent', 100, '2026-11-20 10:00:00', '2026-11-20 10:00:00')), 'error', 'month_closed', '9c insert in the closed month');
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'expenses', 'update', x1, pg_temp.x('Rent', 1600, '2026-11-12 10:00:00', '2026-12-02 10:00:00')), 'error', 'month_closed', '9d amount');
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'expenses', 'update', x1, pg_temp.x('Rent2', 1500, '2026-11-12 10:00:00', '2026-12-02 10:00:00')), 'error', 'month_closed', '9e category (any column)');
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'expenses', 'update', x1, pg_temp.x('Rent', 1500, '2026-11-12 10:00:00', '2026-12-02 10:00:00') || '{"deleted_at": "2026-12-02 10:00:00"}'::jsonb), 'error', 'month_closed', '9f soft delete');
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'expenses', 'delete', x1, pg_temp.x('Rent', 1500, '2026-11-12 10:00:00', '2026-12-02 10:00:00') || '{"deleted_at": "2026-12-02 10:00:00"}'::jsonb), 'error', 'month_closed', '9g delete entry');
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'expenses', 'update', y1, pg_temp.x('Water', 350, '2026-11-25 10:00:00', '2026-12-06 10:00:00')), 'error', 'month_closed', '9h move a December expense into November');
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'expenses', 'update', x2, pg_temp.x('Power', 800, '2026-12-13 10:00:00', '2026-12-06 10:00:00')), 'error', 'month_closed', '9i move a November expense out');
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'expenses', 'insert', x1, pg_temp.x('Rent', 1500, '2026-11-12 10:00:00', '2026-11-12 10:00:00')), 'ignored', 'already_applied', '9j replay');
    IF (SELECT amount FROM expenses WHERE id = x1::uuid) <> 1500 OR (SELECT category FROM expenses WHERE id = x1::uuid) <> 'Rent'
       OR (SELECT deleted_at FROM expenses WHERE id = x1::uuid) IS NOT NULL THEN RAISE EXCEPTION '9k x1 changed'; END IF;
    IF (SELECT expense_date FROM expenses WHERE id = x2::uuid) <> '2026-11-13 10:00:00+00'::timestamptz
       OR (SELECT expense_date FROM expenses WHERE id = y1::uuid) <> '2026-12-03 10:00:00+00'::timestamptz THEN RAISE EXCEPTION '9l dates moved'; END IF;
    IF EXISTS (SELECT 1 FROM expenses WHERE id = x3::uuid) THEN RAISE EXCEPTION '9m refused expense stored'; END IF;

    -- 10. expense validation, other restaurants
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'expenses', 'insert', 'a8000000-0000-4000-8000-000000000001', pg_temp.x('Gas', 0, '2026-12-05 10:00:00', '2026-12-05 10:00:00')), 'error', 'invalid_value', '10a amount 0');
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'expenses', 'insert', 'a8000000-0000-4000-8000-000000000002', pg_temp.x('Gas', 12.5, '2026-12-05 10:00:00', '2026-12-05 10:00:00')), 'error', 'invalid_value', '10b decimal amount');
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'expenses', 'insert', 'a8000000-0000-4000-8000-000000000003', pg_temp.x('Gas', 100, '2026-12-05 10:00:00', '2026-12-05 10:00:00') - 'category'), 'error', 'invalid_value', '10c no category');
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'expenses', 'insert', 'a8000000-0000-4000-8000-000000000004', pg_temp.x('Gas', 100, '2026-12-05 10:00:00', '2026-12-05 10:00:00') - 'expense_date'), 'error', 'invalid_value', '10d no expense_date');
    PERFORM pg_temp.chk(pg_temp.p(r2, a2, 'expenses', 'update', x1, pg_temp.x('Rent', 1, '2026-11-12 10:00:00', '2031-01-01 00:00:00')), 'error', 'id_belongs_to_other_restaurant', '10e hijack');
    -- the closing belongs to restaurant 1: restaurant 2 can still record November expenses and sales
    PERFORM pg_temp.chk(pg_temp.p(r2, a2, 'expenses', 'insert', z1, pg_temp.x('Rent', 1500, '2026-11-12 10:00:00', '2026-11-12 10:00:00')), 'applied', NULL, '10f other restaurant, same month');
    IF (SELECT restaurant_id FROM expenses WHERE id = x1::uuid) <> r1::uuid THEN RAISE EXCEPTION '10g owner of x1 changed'; END IF;

    -- 11. reopening (a newer closing snapshot with status draft) lifts the rule, closing again restores it
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'raw_material_month_closings', 'update', cl, pg_temp.pc('2026-11-01', 'draft', NULL, '2026-12-05 10:00:00')), 'applied', NULL, '11a reopen');
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'expenses', 'update', x1, pg_temp.x('Rent', 1600, '2026-11-12 10:00:00', '2026-12-06 10:00:00')), 'applied', NULL, '11b expense after reopen');
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'sales', 'insert', n4, pg_temp.s(1000, '2026-11-20 08:00:00', '2026-12-06 08:00:00')), 'applied', NULL, '11c sale after reopen');
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'sales', 'update', n2, pg_temp.s(3500, '2026-11-11 08:00:00', '2026-12-06 09:00:00')), 'applied', NULL, '11d amount after reopen');
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'sale_items', 'update', l1, pg_temp.l(n1, 5200, '2026-11-10 08:00:00', '2026-12-06 10:00:00')), 'applied', NULL, '11e line after reopen');
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'raw_material_month_closings', 'update', cl, pg_temp.pc('2026-11-01', 'closed', '2026-12-07 10:00:00', '2026-12-07 10:00:00')), 'applied', NULL, '11f close again');
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'expenses', 'update', x1, pg_temp.x('Rent', 1700, '2026-11-12 10:00:00', '2026-12-08 10:00:00')), 'error', 'month_closed', '11g closed again (expense)');
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'sales', 'update', n2, pg_temp.s(3600, '2026-11-11 08:00:00', '2026-12-08 09:00:00')), 'error', 'month_closed', '11h closed again (sale)');
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'sale_items', 'update', l1, pg_temp.l(n1, 5300, '2026-11-10 08:00:00', '2026-12-08 10:00:00')), 'error', 'month_closed', '11i closed again (line)');

    -- 13. timestamps: PostgreSQL's special words are not timestamps (an 'infinity' updated_at would win forever)
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'waiters', 'insert', 'a9000000-0000-4000-8000-000000000001', jsonb_build_object('full_name', 'T1', 'updated_at', 'infinity')), 'error', 'invalid_value', '13a infinity');
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'waiters', 'insert', 'a9000000-0000-4000-8000-000000000001', jsonb_build_object('full_name', 'T1', 'updated_at', 'now')), 'error', 'invalid_value', '13b now');
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'waiters', 'insert', 'a9000000-0000-4000-8000-000000000001', jsonb_build_object('full_name', 'T1', 'updated_at', 'epoch')), 'error', 'invalid_value', '13c epoch');
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'waiters', 'insert', 'a9000000-0000-4000-8000-000000000001', jsonb_build_object('full_name', 'T1', 'updated_at', '12/31/2026')), 'error', 'invalid_value', '13d other text');
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'waiters', 'insert', 'a9000000-0000-4000-8000-000000000001', jsonb_build_object('full_name', 'T1', 'updated_at', '2026-12-08T10:00:00Z')), 'applied', NULL, '13e Z offset');
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'waiters', 'update', 'a9000000-0000-4000-8000-000000000001', jsonb_build_object('full_name', 'T1', 'updated_at', '2026-12-08 13:00:00+03:00')), 'ignored', 'already_applied', '13f +03:00 is the same instant');
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'waiters', 'update', 'a9000000-0000-4000-8000-000000000001', jsonb_build_object('full_name', 'T2', 'updated_at', '2026-12-08 14:00:00+03')), 'applied', NULL, '13g +03 offset');
    PERFORM pg_temp.chk(pg_temp.p(r1, a1, 'waiters', 'update', 'a9000000-0000-4000-8000-000000000001', jsonb_build_object('full_name', 'T3', 'updated_at', '2026-12-08 10:00:00.000000+00')), 'ignored', 'older_than_server', '13h microseconds + 00 (older than 11:00 UTC)');

    -- 12. exactly the applied entries are in the change_log: refused and ignored ones left no trace
    SELECT count(*) INTO n FROM change_log WHERE restaurant_id = r1::uuid;
    IF n <> (SELECT count(*) FROM tally WHERE r = r1 AND status = 'applied') THEN
        RAISE EXCEPTION '12a change_log has % rows, % entries were applied', n,
            (SELECT count(*) FROM tally WHERE r = r1 AND status = 'applied');
    END IF;
    IF n <= n_log THEN RAISE EXCEPTION '12b nothing was logged after the close'; END IF;
    IF (SELECT count(*) FROM change_log WHERE restaurant_id = r2::uuid) <> 1 THEN RAISE EXCEPTION '12c restaurant 2 log'; END IF;
    IF (SELECT count(*) FROM change_log WHERE restaurant_id = r1::uuid AND record_id = x3) <> 0 THEN RAISE EXCEPTION '12d refused expense logged'; END IF;

    IF schema_version() < 21 THEN RAISE EXCEPTION 'schema_version() < 21'; END IF;
END $$;

SET LOCAL ROLE natra_app;
DO $$
DECLARE s text; refused int := 0;
    stmts text[] := ARRAY[
        'SELECT push_apply_expenses(gen_random_uuid(), gen_random_uuid(), ''{}''::jsonb)',
        'SELECT push_apply_entry(gen_random_uuid(), gen_random_uuid(), ''{}''::jsonb)',
        'SELECT * FROM expenses',
        'UPDATE expenses SET amount = 1',
        'DELETE FROM expenses'];
BEGIN
    FOREACH s IN ARRAY stmts LOOP
        BEGIN EXECUTE s; RAISE EXCEPTION 'natra_app was allowed: %', s;
        EXCEPTION WHEN insufficient_privilege THEN refused := refused + 1; END;
    END LOOP;
    IF refused <> 5 THEN RAISE EXCEPTION 'only % of 5 refused', refused; END IF;
    IF (push_changes(jsonb_build_object('restaurant_id', '11111111-1111-4111-8111-111111111111',
            'device_id', 'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa', 'entries', '[]'::jsonb))->>'ok') <> 'true' THEN
        RAISE EXCEPTION 'natra_app cannot call push_changes';
    END IF;
END $$;
RESET ROLE;

DO $$ BEGIN RAISE NOTICE '021_finalized_financials_test: all checks passed'; END $$;
ROLLBACK;
