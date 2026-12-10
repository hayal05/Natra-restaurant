-- NATRA cloud schema, step 19 (P2-19): a settlement of a receivable applies once.
-- Run as the owner after 018:  psql -v ON_ERROR_STOP=1 -f postgres/019_settlement_once.sql
-- Test: psql -v ON_ERROR_STOP=1 -f postgres/tests/019_settlement_once_test.sql
-- Safe to run again. NEVER re-run 017 or 018 (or 012-015) after 019, and never re-run 019 after 020: they would put the old
-- push_apply_entry / push_changes / push_row_restaurant back.
--
-- THE RULE
--   A sale is settled at most once. Locally `settle_waiter` marks every unsettled sale of a waiter with
--   is_settled = 1 and its own settled_at, and a second settle changes nothing. In the cloud two devices can
--   settle the same sale offline, each with its own settled_at and updated_at. Whatever the order of arrival,
--   the FIRST settlement that reaches the server wins:
--     * stored sale settled, entry also settled with another settled_at, or not settled at all
--         -> the stored is_settled / settled_at are KEPT (settlement is sticky);
--     * if nothing else in the entry differs from the stored row (the normal "second device settled the same
--         sale") -> status `ignored`, code `already_settled`: nothing written, nothing logged, and the client
--         may mark the entry synced;
--     * if the entry also changes something else (e.g. another device reversed the sale meanwhile) -> the
--         other fields are applied (last write wins) with the kept settlement merged in, and the change_log
--         row carries the MERGED row, so pulling devices converge on what the server stores.
--   A settlement can never be undone through sync. The first settled_at is never moved by a later one, so the
--   waiter's receivable (sum of unsettled, unreversed sales) is reduced exactly once per sale.
--   Plain replay of the same entry stays `ignored` / `already_applied`.
--   Consistency check on every sale entry: is_settled needs settled_at, and settled_at needs is_settled.
--
-- WHY THIS FILE ALSO ADDS APPLY FOR `sales` AND `sale_items` (the GAP noted in P2-13/P2-18)
--   Same conventions as 013/014/017/018: full-snapshot upsert by id, last write wins on updated_at, replay is a
--   no-op, owner check before any write, own sub-transaction per entry, DO UPDATE only on the same restaurant.
--   References must exist in THIS restaurant: sales.waiter_id -> `unknown_waiter`, sales.user_id (when set) ->
--   `unknown_user` (push the user first; the apply for `users` is still missing), sale_items.sale_id ->
--   `unknown_sale`, sale_items.item_id -> `unknown_item`.
--
-- CHANGES TO EXISTING FUNCTIONS
--   push_apply_entry: dispatcher gets the branch sales / sale_items -> push_apply_sales.
--   push_row_restaurant: knows sales and sale_items too.
--   push_changes: an apply may return `log_payload` (the row as stored); if present it replaces the pushed
--     payload for the change_log row and is removed from the result. Nothing else changed (copy of 017 + 6 lines).

CREATE OR REPLACE FUNCTION push_row_restaurant(p_table text, p_id uuid) RETURNS uuid
LANGUAGE sql STABLE SET search_path = public, pg_temp AS $$
    SELECT CASE p_table
        WHEN 'waiters'                     THEN (SELECT restaurant_id FROM waiters                     WHERE id = p_id)
        WHEN 'categories'                  THEN (SELECT restaurant_id FROM categories                  WHERE id = p_id)
        WHEN 'items'                       THEN (SELECT restaurant_id FROM items                       WHERE id = p_id)
        WHEN 'raw_materials'               THEN (SELECT restaurant_id FROM raw_materials               WHERE id = p_id)
        WHEN 'raw_material_purchases'      THEN (SELECT restaurant_id FROM raw_material_purchases      WHERE id = p_id)
        WHEN 'raw_material_month_closings' THEN (SELECT restaurant_id FROM raw_material_month_closings WHERE id = p_id)
        WHEN 'sales'                       THEN (SELECT restaurant_id FROM sales                       WHERE id = p_id)
        WHEN 'sale_items'                  THEN (SELECT restaurant_id FROM sale_items                  WHERE id = p_id)
    END
$$;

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
    v_kept    boolean := false;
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

            -- THE RULE (P2-19): settlement is sticky, the first one wins.
            v_eff_settled    := v_settled;
            v_eff_settled_at := v_settled_at;
            IF v_found AND s.is_settled THEN
                v_kept           := (NOT v_settled) OR v_settled_at IS DISTINCT FROM s.settled_at;
                v_eff_settled    := true;
                v_eff_settled_at := s.settled_at;
                -- Nothing but the settlement (and the clock/device) differs: a no-op, not a write.
                IF (s.waiter_id, s.user_id, s.total_quantity, s.total_amount, s.total_cost, s.total_profit,
                    s.payment_method, s.note, s.is_reversed, s.reversed_at, s.created_at, s.deleted_at)
                   IS NOT DISTINCT FROM
                   (v_waiter, v_user, v_tq, v_ta, v_tc, v_tp, v_pm, v_note, v_rev, v_rev_at, v_created, v_deleted) THEN
                    RETURN jsonb_build_object('status', 'ignored',
                        'code', CASE WHEN v_kept THEN 'already_settled' ELSE 'already_applied' END,
                        'message', CASE WHEN v_kept THEN 'this sale is already settled; the first settlement is kept'
                                        ELSE 'the stored row already equals this entry (replay)' END);
                END IF;
            END IF;

            INSERT INTO sales (id, restaurant_id, device_id, waiter_id, user_id, total_quantity, total_amount,
                               total_cost, total_profit, payment_method, is_settled, settled_at, note,
                               is_reversed, reversed_at, created_at, updated_at, deleted_at)
            VALUES (v_id, p_restaurant, v_dev, v_waiter, v_user, v_tq, v_ta, v_tc, v_tp, v_pm,
                    v_eff_settled, v_eff_settled_at, v_note, v_rev, v_rev_at, v_created, v_upd, v_deleted)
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
            IF v_kept THEN
                -- Log the row as stored (first settlement kept), not as pushed.
                RETURN jsonb_build_object('status', 'applied', 'log_payload',
                    pl || jsonb_build_object('is_settled', 1,
                        'settled_at', to_char(v_eff_settled_at AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS.US') || '+00'));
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

-- Dispatcher (018) + the sales branch.
CREATE OR REPLACE FUNCTION push_apply_entry(p_restaurant uuid, p_device uuid, p_entry jsonb)
RETURNS jsonb
LANGUAGE plpgsql
SET search_path = public, pg_temp
AS $$
DECLARE t text := p_entry->>'table_name';
BEGIN
    IF t IN ('waiters', 'categories', 'items') THEN
        RETURN push_apply_master(p_restaurant, p_device, p_entry);
    ELSIF t IN ('raw_materials', 'raw_material_purchases', 'raw_material_month_closings') THEN
        RETURN push_apply_materials(p_restaurant, p_device, p_entry);
    ELSIF t IN ('sales', 'sale_items') THEN
        RETURN push_apply_sales(p_restaurant, p_device, p_entry);
    END IF;
    RETURN jsonb_build_object('status', 'error', 'code', 'not_implemented',
        'message', 'push_changes does not apply ' || t || ' yet');
END;
$$;

-- push_changes: copy of 017 with the log_payload hand-over (see header).
CREATE OR REPLACE FUNCTION push_changes(batch jsonb)
RETURNS jsonb
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
DECLARE
    uuid_re constant text := '^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$';
    v_restaurant uuid;
    v_device     uuid;
    v_entries    jsonb;
    v_existing   uuid;
    v_entry      jsonb;
    v_idx        int;
    v_err        text;
    v_res        jsonb;
    v_results    jsonb := '[]'::jsonb;
    v_errors     int := 0;
    v_seq        bigint;
    v_table      text;
    v_payload    jsonb;
BEGIN
    IF jsonb_typeof(batch) IS DISTINCT FROM 'object' THEN
        RETURN jsonb_build_object('ok', false, 'error', 'invalid_batch', 'message', 'batch must be a JSON object');
    END IF;
    IF jsonb_typeof(batch->'restaurant_id') IS DISTINCT FROM 'string' OR batch->>'restaurant_id' !~ uuid_re THEN
        RETURN jsonb_build_object('ok', false, 'error', 'invalid_restaurant_id', 'message', 'restaurant_id must be a UUID string');
    END IF;
    IF jsonb_typeof(batch->'device_id') IS DISTINCT FROM 'string' OR batch->>'device_id' !~ uuid_re THEN
        RETURN jsonb_build_object('ok', false, 'error', 'invalid_device_id', 'message', 'device_id must be a UUID string');
    END IF;
    v_entries := batch->'entries';
    IF jsonb_typeof(v_entries) IS DISTINCT FROM 'array' THEN
        RETURN jsonb_build_object('ok', false, 'error', 'invalid_entries', 'message', 'entries must be an array');
    END IF;
    IF jsonb_array_length(v_entries) > 1000 THEN
        RETURN jsonb_build_object('ok', false, 'error', 'batch_too_large', 'message', 'at most 1000 entries per batch');
    END IF;

    v_restaurant := (batch->>'restaurant_id')::uuid;
    v_device     := (batch->>'device_id')::uuid;

    -- One push at a time per restaurant: seq order = commit order.
    PERFORM pg_advisory_xact_lock(hashtextextended('natra:push:' || v_restaurant::text, 0));

    -- A device id never moves between restaurants. Checked BEFORE any write.
    SELECT d.restaurant_id INTO v_existing FROM devices d WHERE d.id = v_device;
    IF FOUND AND v_existing <> v_restaurant THEN
        RETURN jsonb_build_object('ok', false, 'error', 'device_belongs_to_other_restaurant',
                                  'message', 'this device is registered to another restaurant');
    END IF;

    INSERT INTO restaurants (id, first_device_id) VALUES (v_restaurant, v_device)
    ON CONFLICT (id) DO NOTHING;

    INSERT INTO devices (id, restaurant_id) VALUES (v_device, v_restaurant)
    ON CONFLICT (id) DO UPDATE SET last_seen_at = now()
    WHERE devices.restaurant_id = EXCLUDED.restaurant_id;

    FOR v_entry, v_idx IN
        SELECT e.value, (e.ordinality - 1)::int FROM jsonb_array_elements(v_entries) WITH ORDINALITY AS e
        ORDER BY e.ordinality
    LOOP
        v_err := push_validate_entry(v_entry, v_restaurant);
        IF v_err IS NOT NULL THEN
            v_res := jsonb_build_object('status', 'error', 'code', 'invalid_entry', 'message', v_err);
        ELSE
            v_res := push_apply_entry(v_restaurant, v_device, v_entry);
        END IF;

        -- P2-15: every APPLIED entry (never ignored, never error) is appended to change_log.
        -- The logged payload is the pushed snapshot with the keys the cloud owns stamped in:
        -- restaurant_id from the batch, device_id from the payload or the batch, id lower-cased.
        IF v_res->>'status' = 'applied' THEN
            -- P2-19: an apply may hand back the row as it was really stored (e.g. the first settlement kept);
            -- that merged snapshot is what gets logged, so pulling devices converge on the stored row.
            IF v_res->'log_payload' IS NOT NULL THEN
                v_entry := jsonb_set(v_entry, '{payload}', v_res->'log_payload');
                v_res   := v_res - 'log_payload';
            END IF;
            v_table   := v_entry->>'table_name';
            v_payload := (v_entry->'payload')
                         || jsonb_build_object('restaurant_id', v_restaurant,
                                               'device_id', push_effective_device(v_restaurant, v_device, v_entry->'payload'));
            IF v_table <> 'settings' THEN
                v_payload := v_payload || jsonb_build_object('id', lower(v_entry->>'record_id'));
            END IF;
            INSERT INTO change_log (restaurant_id, table_name, record_id, op, payload, device_id)
            VALUES (v_restaurant, v_table,
                    CASE WHEN v_table = 'settings' THEN v_entry->>'record_id' ELSE lower(v_entry->>'record_id') END,
                    v_entry->>'operation', v_payload,
                    v_device)   -- the log's device is ALWAYS the device that pushed (pull skips "own" by it)
            RETURNING seq INTO v_seq;
            v_res := v_res || jsonb_build_object('seq', v_seq);
        END IF;

        v_res := jsonb_build_object(
                     'index', v_idx,
                     'queue_id', CASE WHEN jsonb_typeof(v_entry) = 'object' THEN v_entry->'queue_id' END,
                     'table_name', CASE WHEN jsonb_typeof(v_entry) = 'object' THEN v_entry->'table_name' END,
                     'record_id', CASE WHEN jsonb_typeof(v_entry) = 'object' THEN v_entry->'record_id' END)
                 || v_res;
        IF v_res->>'status' = 'error' THEN v_errors := v_errors + 1; END IF;
        v_results := v_results || jsonb_build_array(v_res);
    END LOOP;

    RETURN jsonb_build_object(
        'ok', true,
        'restaurant_id', v_restaurant,
        'device_id', v_device,
        'count', jsonb_array_length(v_entries),
        'errors', v_errors,
        'results', v_results);
END;
$$;

REVOKE ALL ON FUNCTION push_row_restaurant(text, uuid)           FROM PUBLIC;
REVOKE ALL ON FUNCTION push_apply_sales(uuid, uuid, jsonb)       FROM PUBLIC;
REVOKE ALL ON FUNCTION push_apply_entry(uuid, uuid, jsonb)       FROM PUBLIC;
REVOKE ALL ON FUNCTION push_changes(jsonb)                       FROM PUBLIC;
GRANT  EXECUTE ON FUNCTION push_changes(jsonb) TO natra_app;

INSERT INTO schema_version (version, name) VALUES (19, '019_settlement_once')
ON CONFLICT (version) DO NOTHING;
