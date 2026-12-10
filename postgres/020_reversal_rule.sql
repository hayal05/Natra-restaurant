-- NATRA cloud schema, step 20 (P2-20): a reversal is applied once, and its time window is checked
-- against the sale's ORIGINAL created_at.
-- Run as the owner after 019:  psql -v ON_ERROR_STOP=1 -f postgres/020_reversal_rule.sql
-- Test: psql -v ON_ERROR_STOP=1 -f postgres/tests/020_reversal_rule_test.sql
-- Safe to run again. NEVER re-run 019 (or 017/018) after 020: they would put the old push_apply_sales back.
-- Only push_apply_sales is replaced (copy of 019 + the changes below); dispatcher, push_changes and the
-- helpers are untouched.
--
-- LOCAL RULE (services/sales_service.rs::reverse_sale)
--   A sale that is already reversed cannot be reversed again; a sale can only be reversed while its age,
--   in whole hours, is below REVERSAL_WINDOW_HOURS = 24 (age 23:59:59 ok, 24:00:00 refused). A reversal
--   sets is_reversed = 1 and reversed_at; the row is kept.
--
-- THE CLOUD RULES
--   1. WINDOW. An entry that NEWLY reverses a sale (is_reversed = 1, and the stored sale is not reversed yet
--      or does not exist yet) is refused with `error` / `reversal_window_expired` when
--          reversed_at - created_at >= 24 hours
--      where created_at is the ORIGINAL one: the stored value when the sale exists, and that value cannot be
--      changed afterwards (an entry whose created_at differs from the stored one is `invalid_value`, so a
--      device cannot stretch the window). The end of the window is the entry's own reversed_at, NOT the
--      server clock: a device that reversed a sale inside the window but synced days later is accepted, and
--      one that backdates nothing gains nothing. Like the local check there is no lower bound (a clock a few
--      seconds behind is fine). Nothing is written or logged for a refused entry.
--   2. ONCE. Reversal is sticky exactly like settlement (019): once the stored sale is reversed, a later entry
--      cannot undo it or move reversed_at; the first reversal to arrive wins. Nothing but the reversal
--      differs -> `ignored` / `already_reversed` (nothing written or logged, safe to mark synced). The entry
--      also changes something else (e.g. another device settled the sale meanwhile) -> that is applied, the
--      kept reversal is merged in and the change_log row carries the merged row (log_payload, see 019). A
--      sale reversed and settled in different orders on two devices ends up identical on both.
--      An already reversed sale is not window-checked again (its first reversal was accepted).
--      Precedence of the no-op codes when both flags were kept: already_settled, then already_reversed.
--   3. Consistency: is_reversed needs reversed_at, and reversed_at needs is_reversed (as 019 does for settled).
--   Unchanged: LWW (`older_than_server`, checked first), exact replay (`already_applied`), 019 settlement rule.

CREATE OR REPLACE FUNCTION push_apply_sales(p_restaurant uuid, p_device uuid, p_entry jsonb)
RETURNS jsonb
LANGUAGE plpgsql
SET search_path = public, pg_temp
AS $$
DECLARE
    t         text  := p_entry->>'table_name';
    op        text  := p_entry->>'operation';
    pl        jsonb := p_entry->'payload';
    v_id      uuid;
    v_upd     timestamptz;
    v_created timestamptz;
    v_deleted timestamptz;
    v_dev     uuid;
    v_found   boolean;
    v_rest    uuid;
    v_stored  timestamptz;
    v_n       bigint;
    s         sales%ROWTYPE;
    -- sales
    v_waiter  uuid;
    v_user    uuid;
    v_tq      integer;
    v_ta      bigint;
    v_tc      bigint;
    v_tp      bigint;
    v_pm      text;
    v_settled boolean;
    v_settled_at timestamptz;
    v_note    text;
    v_rev     boolean;
    v_rev_at  timestamptz;
    v_kept    boolean := false;      -- the stored settlement was kept
    v_kept_r  boolean := false;      -- the stored reversal was kept
    v_eff_rev boolean;
    v_eff_rev_at timestamptz;
    v_c       timestamptz;   -- ORIGINAL created_at (stored one when the sale exists)
    v_log     jsonb;
    v_eff_settled boolean;
    v_eff_settled_at timestamptz;
    -- sale_items
    v_sale    uuid;
    v_item    uuid;
    v_iname   text;
    v_itype   text;
    v_qty     integer;
    v_up      bigint;
    v_uc      bigint;
    v_lt      bigint;
    v_lc      bigint;
BEGIN
    IF t NOT IN ('sales', 'sale_items') THEN
        RETURN jsonb_build_object('status', 'error', 'code', 'not_implemented',
            'message', 'push_apply_sales does not apply ' || t);
    END IF;

    v_id := (p_entry->>'record_id')::uuid;   -- shape checked by push_validate_entry (012)

    BEGIN
        v_upd := push_pl_ts(pl, 'updated_at');
        IF v_upd IS NULL THEN
            RAISE EXCEPTION 'updated_at is required' USING ERRCODE = '22023';
        END IF;
        v_created := coalesce(push_pl_ts(pl, 'created_at'), v_upd);
        v_deleted := push_pl_ts(pl, 'deleted_at');
        IF op = 'delete' AND v_deleted IS NULL THEN
            RAISE EXCEPTION 'a delete entry needs deleted_at in the payload' USING ERRCODE = '22023';
        END IF;
        v_dev := push_effective_device(p_restaurant, p_device, pl);

        ------------------------------------------------------------------ sales
        IF t = 'sales' THEN
            v_waiter := push_pl_uuid(pl, 'waiter_id');
            IF v_waiter IS NULL THEN
                RAISE EXCEPTION 'waiter_id is required' USING ERRCODE = '22023';
            END IF;
            v_user       := push_pl_uuid(pl, 'user_id');
            v_tq         := coalesce(push_pl_bigint(pl, 'total_quantity'), 0)::integer;
            v_ta         := coalesce(push_pl_bigint(pl, 'total_amount'), 0);
            v_tc         := coalesce(push_pl_bigint(pl, 'total_cost'), 0);
            v_tp         := coalesce(push_pl_bigint(pl, 'total_profit'), 0);
            v_pm         := coalesce(push_pl_text(pl, 'payment_method'), 'cash');
            v_settled    := coalesce(push_pl_bool(pl, 'is_settled'), false);
            v_settled_at := push_pl_ts(pl, 'settled_at');
            v_note       := push_pl_text(pl, 'note');
            v_rev        := coalesce(push_pl_bool(pl, 'is_reversed'), false);
            v_rev_at     := push_pl_ts(pl, 'reversed_at');
            IF v_settled AND v_settled_at IS NULL THEN
                RAISE EXCEPTION 'a settled sale needs settled_at' USING ERRCODE = '22023';
            END IF;
            IF NOT v_settled AND v_settled_at IS NOT NULL THEN
                RAISE EXCEPTION 'settled_at is only allowed on a settled sale' USING ERRCODE = '22023';
            END IF;
            IF v_rev AND v_rev_at IS NULL THEN
                RAISE EXCEPTION 'a reversed sale needs reversed_at' USING ERRCODE = '22023';
            END IF;
            IF NOT v_rev AND v_rev_at IS NOT NULL THEN
                RAISE EXCEPTION 'reversed_at is only allowed on a reversed sale' USING ERRCODE = '22023';
            END IF;

            SELECT * INTO s FROM sales WHERE id = v_id FOR UPDATE;
            v_found := FOUND;
            IF v_found THEN
                IF s.restaurant_id <> p_restaurant THEN
                    RETURN jsonb_build_object('status', 'error', 'code', 'id_belongs_to_other_restaurant',
                        'message', 'this id already exists under another restaurant');
                END IF;
                IF v_upd < s.updated_at THEN
                    RETURN jsonb_build_object('status', 'ignored', 'code', 'older_than_server',
                        'message', 'the stored row is newer (last write wins)');
                END IF;
            END IF;

            -- created_at is the start of the reversal window and never changes after the first push.
            IF v_found THEN
                IF push_pl_ts(pl, 'created_at') IS NOT NULL AND push_pl_ts(pl, 'created_at') IS DISTINCT FROM s.created_at THEN
                    RAISE EXCEPTION 'created_at of a stored sale cannot change' USING ERRCODE = '22023';
                END IF;
                v_created := s.created_at;
            END IF;
            v_c := v_created;

            IF NOT EXISTS (SELECT 1 FROM waiters w WHERE w.id = v_waiter AND w.restaurant_id = p_restaurant) THEN
                RETURN jsonb_build_object('status', 'error', 'code', 'unknown_waiter',
                    'message', 'waiter_id does not exist in this restaurant (push the waiter first)');
            END IF;
            IF v_user IS NOT NULL AND NOT EXISTS (SELECT 1 FROM users u WHERE u.id = v_user AND u.restaurant_id = p_restaurant) THEN
                RETURN jsonb_build_object('status', 'error', 'code', 'unknown_user',
                    'message', 'user_id does not exist in this restaurant (push the user first)');
            END IF;

            -- Exact replay.
            IF v_found AND (s.device_id, s.waiter_id, s.user_id, s.total_quantity, s.total_amount, s.total_cost,
                            s.total_profit, s.payment_method, s.is_settled, s.settled_at, s.note, s.is_reversed,
                            s.reversed_at, s.created_at, s.updated_at, s.deleted_at)
                           IS NOT DISTINCT FROM
                           (v_dev, v_waiter, v_user, v_tq, v_ta, v_tc, v_tp, v_pm, v_settled, v_settled_at, v_note,
                            v_rev, v_rev_at, v_created, v_upd, v_deleted) THEN
                RETURN jsonb_build_object('status', 'ignored', 'code', 'already_applied',
                    'message', 'the stored row already equals this entry (replay)');
            END IF;

            -- RULE 1 (P2-20): a NEW reversal must fall inside the window, measured from the sale's ORIGINAL
            -- created_at to the reversal's own reversed_at (the moment the cashier pressed the button on the
            -- device), never to the server's clock: a device may push days later. Same limit as the local
            -- check (age in whole hours < 24, i.e. strictly under 24:00:00). An already reversed sale is not
            -- checked again (the first reversal was accepted): see rule 2.
            IF v_rev AND NOT (v_found AND s.is_reversed) AND v_rev_at - v_c >= interval '24 hours' THEN
                RETURN jsonb_build_object('status', 'error', 'code', 'reversal_window_expired',
                    'message', 'sales can only be reversed within 24 hours of the sale');
            END IF;

            -- RULE 2 (P2-20) and P2-19: settlement AND reversal are sticky; the first one to arrive wins.
            v_eff_settled    := v_settled;
            v_eff_settled_at := v_settled_at;
            v_eff_rev        := v_rev;
            v_eff_rev_at     := v_rev_at;
            IF v_found AND s.is_settled THEN
                v_kept           := (NOT v_settled) OR v_settled_at IS DISTINCT FROM s.settled_at;
                v_eff_settled    := true;
                v_eff_settled_at := s.settled_at;
            END IF;
            IF v_found AND s.is_reversed THEN
                v_kept_r     := (NOT v_rev) OR v_rev_at IS DISTINCT FROM s.reversed_at;
                v_eff_rev    := true;
                v_eff_rev_at := s.reversed_at;
            END IF;
            -- Nothing but a settlement / reversal that is already there (and the clock/device) differs: a no-op.
            IF v_found AND (s.is_settled OR s.is_reversed)
               AND (s.waiter_id, s.user_id, s.total_quantity, s.total_amount, s.total_cost, s.total_profit,
                    s.payment_method, s.is_settled, s.settled_at, s.note, s.is_reversed, s.reversed_at,
                    s.created_at, s.deleted_at)
                   IS NOT DISTINCT FROM
                   (v_waiter, v_user, v_tq, v_ta, v_tc, v_tp, v_pm, v_eff_settled, v_eff_settled_at, v_note,
                    v_eff_rev, v_eff_rev_at, v_created, v_deleted) THEN
                RETURN jsonb_build_object('status', 'ignored',
                    'code', CASE WHEN v_kept THEN 'already_settled'
                                 WHEN v_kept_r THEN 'already_reversed'
                                 ELSE 'already_applied' END,
                    'message', CASE WHEN v_kept THEN 'this sale is already settled; the first settlement is kept'
                                    WHEN v_kept_r THEN 'this sale is already reversed; the first reversal is kept'
                                    ELSE 'the stored row already equals this entry (replay)' END);
            END IF;

            INSERT INTO sales (id, restaurant_id, device_id, waiter_id, user_id, total_quantity, total_amount,
                               total_cost, total_profit, payment_method, is_settled, settled_at, note,
                               is_reversed, reversed_at, created_at, updated_at, deleted_at)
            VALUES (v_id, p_restaurant, v_dev, v_waiter, v_user, v_tq, v_ta, v_tc, v_tp, v_pm,
                    v_eff_settled, v_eff_settled_at, v_note, v_eff_rev, v_eff_rev_at, v_created, v_upd, v_deleted)
            ON CONFLICT (id) DO UPDATE SET
                device_id = EXCLUDED.device_id, waiter_id = EXCLUDED.waiter_id, user_id = EXCLUDED.user_id,
                total_quantity = EXCLUDED.total_quantity, total_amount = EXCLUDED.total_amount,
                total_cost = EXCLUDED.total_cost, total_profit = EXCLUDED.total_profit,
                payment_method = EXCLUDED.payment_method, is_settled = EXCLUDED.is_settled,
                settled_at = EXCLUDED.settled_at, note = EXCLUDED.note, is_reversed = EXCLUDED.is_reversed,
                reversed_at = EXCLUDED.reversed_at, created_at = EXCLUDED.created_at,
                updated_at = EXCLUDED.updated_at, deleted_at = EXCLUDED.deleted_at
            WHERE sales.restaurant_id = EXCLUDED.restaurant_id AND
                  (sales.device_id, sales.waiter_id, sales.user_id, sales.total_quantity, sales.total_amount,
                   sales.total_cost, sales.total_profit, sales.payment_method, sales.is_settled, sales.settled_at,
                   sales.note, sales.is_reversed, sales.reversed_at, sales.created_at, sales.updated_at,
                   sales.deleted_at)
                  IS DISTINCT FROM
                  (EXCLUDED.device_id, EXCLUDED.waiter_id, EXCLUDED.user_id, EXCLUDED.total_quantity,
                   EXCLUDED.total_amount, EXCLUDED.total_cost, EXCLUDED.total_profit, EXCLUDED.payment_method,
                   EXCLUDED.is_settled, EXCLUDED.settled_at, EXCLUDED.note, EXCLUDED.is_reversed,
                   EXCLUDED.reversed_at, EXCLUDED.created_at, EXCLUDED.updated_at, EXCLUDED.deleted_at);

            GET DIAGNOSTICS v_n = ROW_COUNT;
            IF v_n = 0 THEN
                IF push_row_restaurant(t, v_id) IS DISTINCT FROM p_restaurant THEN   -- defence in depth (017)
                    RETURN jsonb_build_object('status', 'error', 'code', 'id_belongs_to_other_restaurant',
                        'message', 'this id already exists under another restaurant');
                END IF;
                RETURN jsonb_build_object('status', 'ignored', 'code', 'already_applied',
                    'message', 'the stored row already equals this entry (replay)');
            END IF;
            IF v_kept OR v_kept_r THEN
                -- Log the row as stored (first settlement / first reversal kept), not as pushed.
                v_log := pl;
                IF v_eff_settled THEN
                    v_log := v_log || jsonb_build_object('is_settled', 1,
                        'settled_at', to_char(v_eff_settled_at AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS.US') || '+00');
                END IF;
                IF v_eff_rev THEN
                    v_log := v_log || jsonb_build_object('is_reversed', 1,
                        'reversed_at', to_char(v_eff_rev_at AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS.US') || '+00');
                END IF;
                RETURN jsonb_build_object('status', 'applied', 'log_payload', v_log);
            END IF;
            RETURN jsonb_build_object('status', 'applied');
        END IF;

        ------------------------------------------------------------------ sale_items
        v_sale  := push_pl_uuid(pl, 'sale_id');
        v_item  := push_pl_uuid(pl, 'item_id');
        v_iname := push_pl_text(pl, 'item_name');
        v_itype := push_pl_text(pl, 'item_type');
        v_qty   := push_pl_bigint(pl, 'quantity')::integer;
        v_up    := push_pl_bigint(pl, 'unit_price');
        v_uc    := push_pl_bigint(pl, 'unit_cost');
        v_lt    := push_pl_bigint(pl, 'line_total');
        v_lc    := coalesce(push_pl_bigint(pl, 'line_cost'), 0);
        IF v_sale IS NULL OR v_item IS NULL OR v_iname IS NULL OR v_itype IS NULL OR v_qty IS NULL
           OR v_up IS NULL OR v_lt IS NULL THEN
            RAISE EXCEPTION 'sale_id, item_id, item_name, item_type, quantity, unit_price and line_total are required'
                USING ERRCODE = '22023';
        END IF;

        SELECT restaurant_id, updated_at INTO v_rest, v_stored FROM sale_items WHERE id = v_id FOR UPDATE;
        v_found := FOUND;
        IF v_found THEN
            IF v_rest <> p_restaurant THEN
                RETURN jsonb_build_object('status', 'error', 'code', 'id_belongs_to_other_restaurant',
                    'message', 'this id already exists under another restaurant');
            END IF;
            IF v_upd < v_stored THEN
                RETURN jsonb_build_object('status', 'ignored', 'code', 'older_than_server',
                    'message', 'the stored row is newer (last write wins)');
            END IF;
        END IF;
        IF NOT EXISTS (SELECT 1 FROM sales x WHERE x.id = v_sale AND x.restaurant_id = p_restaurant) THEN
            RETURN jsonb_build_object('status', 'error', 'code', 'unknown_sale',
                'message', 'sale_id does not exist in this restaurant (push the sale first)');
        END IF;
        IF NOT EXISTS (SELECT 1 FROM items x WHERE x.id = v_item AND x.restaurant_id = p_restaurant) THEN
            RETURN jsonb_build_object('status', 'error', 'code', 'unknown_item',
                'message', 'item_id does not exist in this restaurant (push the item first)');
        END IF;

        INSERT INTO sale_items (id, restaurant_id, device_id, sale_id, item_id, item_name, item_type, quantity,
                                unit_price, unit_cost, line_total, line_cost, created_at, updated_at, deleted_at)
        VALUES (v_id, p_restaurant, v_dev, v_sale, v_item, v_iname, v_itype, v_qty, v_up, v_uc, v_lt, v_lc,
                v_created, v_upd, v_deleted)
        ON CONFLICT (id) DO UPDATE SET
            device_id = EXCLUDED.device_id, sale_id = EXCLUDED.sale_id, item_id = EXCLUDED.item_id,
            item_name = EXCLUDED.item_name, item_type = EXCLUDED.item_type, quantity = EXCLUDED.quantity,
            unit_price = EXCLUDED.unit_price, unit_cost = EXCLUDED.unit_cost, line_total = EXCLUDED.line_total,
            line_cost = EXCLUDED.line_cost, created_at = EXCLUDED.created_at, updated_at = EXCLUDED.updated_at,
            deleted_at = EXCLUDED.deleted_at
        WHERE sale_items.restaurant_id = EXCLUDED.restaurant_id AND
              (sale_items.device_id, sale_items.sale_id, sale_items.item_id, sale_items.item_name,
               sale_items.item_type, sale_items.quantity, sale_items.unit_price, sale_items.unit_cost,
               sale_items.line_total, sale_items.line_cost, sale_items.created_at, sale_items.updated_at,
               sale_items.deleted_at)
              IS DISTINCT FROM
              (EXCLUDED.device_id, EXCLUDED.sale_id, EXCLUDED.item_id, EXCLUDED.item_name, EXCLUDED.item_type,
               EXCLUDED.quantity, EXCLUDED.unit_price, EXCLUDED.unit_cost, EXCLUDED.line_total,
               EXCLUDED.line_cost, EXCLUDED.created_at, EXCLUDED.updated_at, EXCLUDED.deleted_at);

        GET DIAGNOSTICS v_n = ROW_COUNT;
        IF v_n = 0 THEN
            IF push_row_restaurant(t, v_id) IS DISTINCT FROM p_restaurant THEN
                RETURN jsonb_build_object('status', 'error', 'code', 'id_belongs_to_other_restaurant',
                    'message', 'this id already exists under another restaurant');
            END IF;
            RETURN jsonb_build_object('status', 'ignored', 'code', 'already_applied',
                'message', 'the stored row already equals this entry (replay)');
        END IF;
        RETURN jsonb_build_object('status', 'applied');

    EXCEPTION
        WHEN unique_violation THEN
            RETURN jsonb_build_object('status', 'error', 'code', 'unique_conflict', 'message', SQLERRM);
        WHEN OTHERS THEN
            RETURN jsonb_build_object('status', 'error', 'code', 'invalid_value', 'message', SQLERRM);
    END;
END;
$$;
REVOKE ALL ON FUNCTION push_apply_sales(uuid, uuid, jsonb) FROM PUBLIC;

INSERT INTO schema_version (version, name) VALUES (20, '020_reversal_rule')
ON CONFLICT (version) DO NOTHING;
