-- NATRA cloud schema, step 21 (P2-21): financials of a closed accounting month cannot be edited.
-- Run as the owner after 020:  psql -v ON_ERROR_STOP=1 -f postgres/021_finalized_financials.sql
-- Test: psql -v ON_ERROR_STOP=1 -f postgres/tests/021_finalized_financials_test.sql
-- Safe to run again. NEVER re-run 019 or 020 (or 017/018, 012-015) after 021: they would put the old
-- push_apply_sales / push_apply_entry back and switch the new rule off.
--
-- LOCAL RULES MIRRORED (migrations/012 + 013, both keyed on a `closed` raw_material_month_closings row)
--   012 (purchases)  -> already done in 018.
--   013 (sales)      insert                      -> month of created_at
--                    update of created_at, total_amount, total_cost, is_reversed
--                                                -> month of the old AND the new created_at
--                    delete                      -> month of created_at
--                    NOT guarded: settlement (is_settled / settled_at) and the non-financial columns, because
--                    settling changes receivables, not historical profit.
--   013 (expenses)   insert / ANY update / delete -> month of expense_date (old AND new for an update).
--   The month is decided in Ethiopia time: instant + 3 hours (push_month_is_closed, 018). A closing row counts
--   when it is `closed`, soft-deleted or not, exactly like the local guard.
--
-- THE CLOUD RULES
--   Answer for a refused entry: status `error`, code `month_closed`; nothing is written, nothing is logged.
--   1. SALES. Refused: a sale that is not stored yet and whose created_at month is closed (first push), and any
--      entry that changes total_amount, total_cost, total_profit, is_reversed, created_at or deleted_at of a
--      stored sale of a closed month (a soft delete is the cloud form of the local DELETE). total_profit is added
--      to the local list because it is derived from the other two. The comparison uses the EFFECTIVE values after
--      the sticky settlement/reversal merge of 019/020, so an entry that merely repeats or fails to repeat a kept
--      reversal is not a change. A settlement (and waiter, quantity, payment method, note) is still accepted in a
--      closed month. created_at of a stored sale cannot change (020), so old month = new month.
--   2. SALE LINES (cloud-only hardening). sale_items of a sale in a closed month are frozen too: an entry that
--      creates or changes a line is refused when the month of the parent sale (the new parent, and the stored
--      parent when the line moves) is closed. The local triggers do not guard sale_items; the cloud does,
--      because line_total / line_cost are the sale's financials and a device must not rewrite them.
--   3. EXPENSES. push_apply_expenses is new (expenses were `not_implemented` until now). Same conventions as 013/018:
--      full-snapshot upsert by id, last write wins on updated_at, replay = no-op, owner check, own sub-transaction.
--      Refused: insert in a closed month; ANY change of a stored expense whose old or new expense_date month is
--      closed (incl. soft delete and `delete` entries). category and expense_date are required, amount must be an
--      integer above 0.
--   ORDER OF CHECKS (first match answers):
--      sales:    owner -> older_than_server (LWW) -> created_at forged -> unknown_waiter/user -> exact replay
--                -> reversal_window_expired (020) -> month_closed -> sticky merge / no-op / write
--      lines:    owner -> older_than_server -> unknown_sale -> unknown_item -> month_closed (a replay is exempt) -> write
--      expenses: owner -> older_than_server -> exact replay -> month_closed -> write
--      The replay check comes BEFORE the month check on purpose: an entry applied while the month was open and
--      retried after it closed stays `ignored` / `already_applied`, not a permanent error.
--      Precedence note: a NEW reversal that is both outside the 24 h window and in a closed month answers
--      `reversal_window_expired` (020 is checked first).
--   CONSEQUENCE FOR THE CLIENT (Phase 3): as for purchases (018), `month_closed` is a permanent per-entry refusal.
--      A sale or expense recorded offline before another device closed the month, but pushed after, is refused;
--      the sync client must keep it visible instead of retrying, and the month must be reopened (a newer closing
--      entry with status draft) before it can land. A sale's lines are pushed after the sale: when the sale is
--      refused, its lines answer `unknown_sale` (or `month_closed` if the sale arrived before the close).
--
-- ALSO FIXED HERE (found when the test files were first run on a real PostgreSQL 16)
--   push_pl_ts (013) cast any text with ::timestamptz, so PostgreSQL's special words were accepted as a
--   timestamp: 'yesterday', 'now', 'epoch' and above all 'infinity', which as updated_at would win last-write-wins
--   forever. It now accepts only a date, a date-time without offset (read as UTC), or a date-time with an explicit
--   offset (Z, +03, +03:00, +0300); anything else is `invalid_value`. All payload formats in SYNC_PAYLOADS.md and
--   everything the earlier steps write (e.g. '...+00') still pass.
--
-- CHANGES TO EXISTING FUNCTIONS
--   push_pl_ts: stricter (see above). push_apply_sales: copy of 020 + the month rule for sales and sale_items. push_apply_entry: dispatcher gets
--   `expenses`. push_row_restaurant: knows `expenses`. push_changes and everything else untouched.

DO $$
BEGIN
    IF to_regprocedure('push_apply_sales(uuid,uuid,jsonb)') IS NULL
       OR to_regprocedure('push_month_is_closed(uuid,timestamptz)') IS NULL
       OR NOT EXISTS (SELECT 1 FROM schema_version WHERE version = 20) THEN
        RAISE EXCEPTION '021 needs 020 first (run the files in numeric order)';
    END IF;
END $$;

-- Timestamp reader (013), now strict (see header). Private helper.
CREATE OR REPLACE FUNCTION push_pl_ts(p jsonb, k text) RETURNS timestamptz
LANGUAGE plpgsql STABLE SET search_path = public, pg_temp AS $$
DECLARE s text;
BEGIN
    IF p->k IS NULL OR jsonb_typeof(p->k) = 'null' THEN RETURN NULL; END IF;
    IF jsonb_typeof(p->k) <> 'string' THEN
        RAISE EXCEPTION '% must be a string', k USING ERRCODE = '22023';
    END IF;
    s := btrim(p->>k);
    IF s ~ '^[0-9]{4}-[0-9]{2}-[0-9]{2}$' THEN
        s := s || ' 00:00:00+00';
    ELSIF s ~ '^[0-9]{4}-[0-9]{2}-[0-9]{2}[ T][0-9]{2}:[0-9]{2}(:[0-9]{2}([.][0-9]+)?)?$' THEN
        s := s || '+00';                       -- SQLite text is UTC without an offset
    ELSIF s !~ '^[0-9]{4}-[0-9]{2}-[0-9]{2}[ T][0-9]{2}:[0-9]{2}(:[0-9]{2}([.][0-9]+)?)?(Z|[+-][0-9]{2}(:?[0-9]{2})?)$' THEN
        RAISE EXCEPTION '% is not a valid timestamp', k USING ERRCODE = '22007';   -- no 'infinity', 'now', 'yesterday'...
    END IF;
    RETURN s::timestamptz;
END;
$$;
REVOKE ALL ON FUNCTION push_pl_ts(jsonb, text) FROM PUBLIC;

-- Owner lookup (019) + expenses. NULL if the id does not exist.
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
        WHEN 'expenses'                    THEN (SELECT restaurant_id FROM expenses                    WHERE id = p_id)
    END
$$;

CREATE OR REPLACE FUNCTION push_apply_expenses(p_restaurant uuid, p_device uuid, p_entry jsonb)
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
    v_n       bigint;
    e         expenses%ROWTYPE;
    v_cat     text;
    v_desc    text;
    v_amt     bigint;
    v_date    timestamptz;
    v_note    text;
BEGIN
    IF t <> 'expenses' THEN
        RETURN jsonb_build_object('status', 'error', 'code', 'not_implemented',
            'message', 'push_apply_expenses does not apply ' || t);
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
        v_dev  := push_effective_device(p_restaurant, p_device, pl);
        v_cat  := push_pl_text(pl, 'category');
        v_desc := push_pl_text(pl, 'description');
        v_amt  := push_pl_bigint(pl, 'amount');
        v_date := push_pl_ts(pl, 'expense_date');
        v_note := push_pl_text(pl, 'note');
        IF v_cat IS NULL OR v_amt IS NULL OR v_date IS NULL THEN
            RAISE EXCEPTION 'category, amount and expense_date are required' USING ERRCODE = '22023';
        END IF;
        IF v_amt <= 0 THEN
            RAISE EXCEPTION 'amount must be above 0' USING ERRCODE = '22023';
        END IF;

        SELECT * INTO e FROM expenses WHERE id = v_id FOR UPDATE;
        v_found := FOUND;
        IF v_found THEN
            IF e.restaurant_id <> p_restaurant THEN
                RETURN jsonb_build_object('status', 'error', 'code', 'id_belongs_to_other_restaurant',
                    'message', 'this id already exists under another restaurant');
            END IF;
            IF v_upd < e.updated_at THEN
                RETURN jsonb_build_object('status', 'ignored', 'code', 'older_than_server',
                    'message', 'the stored row is newer (last write wins)');
            END IF;
        END IF;

        -- Exact replay first (see header): a retried, already applied entry is never a month_closed error.
        IF v_found AND (e.device_id, e.category, e.description, e.amount, e.expense_date, e.note, e.created_at,
                        e.updated_at, e.deleted_at)
                       IS NOT DISTINCT FROM
                       (v_dev, v_cat, v_desc, v_amt, v_date, v_note, v_created, v_upd, v_deleted) THEN
            RETURN jsonb_build_object('status', 'ignored', 'code', 'already_applied',
                'message', 'the stored row already equals this entry (replay)');
        END IF;

        -- RULE (P2-21, mirror of local triggers 013): insert -> month of the new date; any change -> month of the
        -- STORED date and of the new date (moving an expense into or out of a closed month is refused too).
        IF push_month_is_closed(p_restaurant, v_date)
           OR (v_found AND push_month_is_closed(p_restaurant, e.expense_date)) THEN
            RETURN jsonb_build_object('status', 'error', 'code', 'month_closed',
                'message', 'the accounting month of this expense is closed; reopen it before changing expenses');
        END IF;

        INSERT INTO expenses (id, restaurant_id, device_id, category, description, amount, expense_date, note,
                              created_at, updated_at, deleted_at)
        VALUES (v_id, p_restaurant, v_dev, v_cat, v_desc, v_amt, v_date, v_note, v_created, v_upd, v_deleted)
        ON CONFLICT (id) DO UPDATE SET
            device_id = EXCLUDED.device_id, category = EXCLUDED.category, description = EXCLUDED.description,
            amount = EXCLUDED.amount, expense_date = EXCLUDED.expense_date, note = EXCLUDED.note,
            created_at = EXCLUDED.created_at, updated_at = EXCLUDED.updated_at, deleted_at = EXCLUDED.deleted_at
        WHERE expenses.restaurant_id = EXCLUDED.restaurant_id AND
              (expenses.device_id, expenses.category, expenses.description, expenses.amount, expenses.expense_date,
               expenses.note, expenses.created_at, expenses.updated_at, expenses.deleted_at)
              IS DISTINCT FROM
              (EXCLUDED.device_id, EXCLUDED.category, EXCLUDED.description, EXCLUDED.amount, EXCLUDED.expense_date,
               EXCLUDED.note, EXCLUDED.created_at, EXCLUDED.updated_at, EXCLUDED.deleted_at);

        GET DIAGNOSTICS v_n = ROW_COUNT;
        IF v_n = 0 THEN
            IF push_row_restaurant(t, v_id) IS DISTINCT FROM p_restaurant THEN   -- defence in depth (017)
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
    si        sale_items%ROWTYPE;
    v_pc      timestamptz;   -- created_at of the parent sale(s), for the closed-month check
    v_pc_old  timestamptz;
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
            -- RULE (P2-21, mirror of local trigger 013): financials of a sale in a closed month are frozen.
            -- The month is that of the ORIGINAL created_at (cannot change, see above), in Ethiopia time.
            -- Refused: a first push, or any change of total_amount / total_cost / total_profit / is_reversed /
            -- created_at / deleted_at (soft delete = the local DELETE guard). Allowed: settlement and the other
            -- non-financial columns (waiter, quantity, payment method, note), as locally. The comparison uses the
            -- EFFECTIVE values (after the sticky merge), so an entry that only repeats a kept reversal is no change.
            IF push_month_is_closed(p_restaurant, v_c)
               AND (NOT v_found
                    OR (s.total_amount, s.total_cost, s.total_profit, s.is_reversed, s.created_at, s.deleted_at)
                       IS DISTINCT FROM (v_ta, v_tc, v_tp, v_eff_rev, v_created, v_deleted)) THEN
                RETURN jsonb_build_object('status', 'error', 'code', 'month_closed',
                    'message', 'the accounting month of this sale is closed; reopen it before changing sale financials');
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

        SELECT * INTO si FROM sale_items WHERE id = v_id FOR UPDATE;
        v_found := FOUND;
        v_rest := si.restaurant_id;
        v_stored := si.updated_at;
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

        -- RULE (P2-21, cloud-only hardening; the local triggers guard `sales` only): the lines of a sale in a
        -- closed month are frozen too, because line_total / line_cost are the sale's financials. Refused when the
        -- entry would CHANGE the stored row (or creates it) and the month of the parent sale (new parent, and the
        -- stored parent when the line moves) is closed. An exact replay is never refused (retry after closing).
        IF NOT (v_found AND (si.device_id, si.sale_id, si.item_id, si.item_name, si.item_type, si.quantity,
                             si.unit_price, si.unit_cost, si.line_total, si.line_cost, si.created_at,
                             si.updated_at, si.deleted_at)
                            IS NOT DISTINCT FROM
                            (v_dev, v_sale, v_item, v_iname, v_itype, v_qty, v_up, v_uc, v_lt, v_lc, v_created,
                             v_upd, v_deleted)) THEN
            SELECT x.created_at INTO v_pc FROM sales x WHERE x.id = v_sale;
            IF v_found THEN
                SELECT x.created_at INTO v_pc_old FROM sales x WHERE x.id = si.sale_id;
            END IF;
            IF push_month_is_closed(p_restaurant, v_pc) OR push_month_is_closed(p_restaurant, v_pc_old) THEN
                RETURN jsonb_build_object('status', 'error', 'code', 'month_closed',
                    'message', 'the accounting month of this sale is closed; reopen it before changing its lines');
            END IF;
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

-- Dispatcher (019) + the expenses branch.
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
    ELSIF t = 'expenses' THEN
        RETURN push_apply_expenses(p_restaurant, p_device, p_entry);
    END IF;
    RETURN jsonb_build_object('status', 'error', 'code', 'not_implemented',
        'message', 'push_changes does not apply ' || t || ' yet');
END;
$$;

REVOKE ALL ON FUNCTION push_row_restaurant(text, uuid)          FROM PUBLIC;
REVOKE ALL ON FUNCTION push_apply_sales(uuid, uuid, jsonb)      FROM PUBLIC;
REVOKE ALL ON FUNCTION push_apply_expenses(uuid, uuid, jsonb)   FROM PUBLIC;
REVOKE ALL ON FUNCTION push_apply_entry(uuid, uuid, jsonb)      FROM PUBLIC;

INSERT INTO schema_version (version, name) VALUES (21, '021_finalized_financials')
ON CONFLICT (version) DO NOTHING;
