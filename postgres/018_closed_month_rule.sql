-- NATRA cloud schema, step 18 (P2-18): purchases into a closed month are rejected.
-- Run as the owner after 017:  psql -v ON_ERROR_STOP=1 -f postgres/018_closed_month_rule.sql
-- Test: psql -v ON_ERROR_STOP=1 -f postgres/tests/018_closed_month_rule_test.sql
-- Safe to run again. NEVER re-run 017 (or 012-015) after 018, and never re-run 018 after 019: they would put the old
-- push_apply_entry / push_row_restaurant back and switch the new apply off.
--
-- THE RULE (mirror of the local triggers in migrations/012_guard_closed_material_purchases.sql)
--   A purchase whose purchase_date falls in a month with a `closed` raw_material_month_closings row
--   of the same restaurant cannot be recorded or changed. The month is decided in Ethiopia time:
--   (instant AT UTC) + 3 hours, first of that month, exactly like date(x,'+3 hours') locally. So
--   2026-11-30 21:00:00 UTC is already December. Applies to:
--     insert                                          -> month of the new purchase_date
--     update (incl. soft delete, `delete` entries)    -> month of the STORED date AND of the new date
--                                                        (moving a purchase into or out of a closed
--                                                        month is refused)
--   Answer: status `error`, code `month_closed`; nothing is written, nothing is logged.
--   Like the local guard, a closing row counts when it is `closed`, whether or not it is soft-deleted.
--
--   ORDER OF CHECKS for a purchase entry (first match answers):
--     owner of the id -> older_than_server (LWW) -> unknown_material -> exact replay -> month_closed -> write
--   The replay check comes BEFORE the month check on purpose: a purchase that was applied while the
--   month was open and is retried after the month closed (lost reply, retry) must stay
--   `ignored / already_applied`, not turn into a permanent error.
--
--   CONSEQUENCE FOR THE CLIENT (Phase 3): a purchase recorded offline BEFORE another device closed the
--   month, but pushed AFTER, is refused with `month_closed`. That is a per-entry, permanent refusal
--   (retrying cannot help); the sync client must keep it visible instead of retrying forever, and the
--   month has to be reopened (a newer closing entry with status draft) before the purchase can land.
--
-- WHY THIS FILE ALSO ADDS APPLY FOR THREE TABLES
--   The rule needs the cloud to know the purchases and the closing status. Until now only waiters,
--   categories and items were applied (the "GAP" noted in P2-13). Added here, same conventions as 013/014/017
--   (full-snapshot upsert by id, last write wins on updated_at, replay = no-op, owner check, own
--   sub-transaction per entry): raw_materials, raw_material_purchases, raw_material_month_closings (header).
--   Still `not_implemented`: closing lines, closing audit, expenses, sales, sale_items, users, settings.
--
-- STRUCTURE: the 017 push_apply_entry is renamed to push_apply_master (body untouched, serves the
--   three master tables). push_apply_entry becomes a small dispatcher, so push_changes is untouched and
--   later groups only add one more branch. push_row_restaurant now knows the three new tables.
--
-- Result codes added: month_closed, unknown_material (raw_material_id missing or of another restaurant).
-- All others as before: applied | ignored/older_than_server | ignored/already_applied |
--   error/id_belongs_to_other_restaurant | unique_conflict | invalid_value.

DO $$
BEGIN
    IF to_regprocedure('push_effective_device(uuid,uuid,jsonb)') IS NULL THEN
        RAISE EXCEPTION '018 needs 017 first (run the files in numeric order)';
    END IF;
    -- Only the first run renames; afterwards push_apply_entry is already the dispatcher.
    IF to_regprocedure('push_apply_master(uuid,uuid,jsonb)') IS NULL THEN
        ALTER FUNCTION push_apply_entry(uuid, uuid, jsonb) RENAME TO push_apply_master;
    END IF;
END $$;

-- Payload reader for a stock quantity (JSON number -> double precision). Private helper.
CREATE OR REPLACE FUNCTION push_pl_double(p jsonb, k text) RETURNS double precision
LANGUAGE plpgsql STABLE SET search_path = public, pg_temp AS $$
BEGIN
    IF p->k IS NULL OR jsonb_typeof(p->k) = 'null' THEN RETURN NULL; END IF;
    IF jsonb_typeof(p->k) <> 'number' THEN
        RAISE EXCEPTION '% must be a number', k USING ERRCODE = '22023';
    END IF;
    RETURN (p->>k)::double precision;
END;
$$;

-- Is the Ethiopia-time month of this instant closed for this restaurant?
CREATE OR REPLACE FUNCTION push_month_is_closed(p_restaurant uuid, p_at timestamptz) RETURNS boolean
LANGUAGE sql STABLE SET search_path = public, pg_temp AS $$
    SELECT p_at IS NOT NULL AND EXISTS (
        SELECT 1 FROM raw_material_month_closings c
        WHERE c.restaurant_id = p_restaurant
          AND c.status = 'closed'
          AND c.period_month = date_trunc('month', (p_at AT TIME ZONE 'UTC') + interval '3 hours')::date)
$$;

-- Owner lookup (017) extended to the three new tables. NULL if the id does not exist.
CREATE OR REPLACE FUNCTION push_row_restaurant(p_table text, p_id uuid) RETURNS uuid
LANGUAGE sql STABLE SET search_path = public, pg_temp AS $$
    SELECT CASE p_table
        WHEN 'waiters'                     THEN (SELECT restaurant_id FROM waiters                     WHERE id = p_id)
        WHEN 'categories'                  THEN (SELECT restaurant_id FROM categories                  WHERE id = p_id)
        WHEN 'items'                       THEN (SELECT restaurant_id FROM items                       WHERE id = p_id)
        WHEN 'raw_materials'               THEN (SELECT restaurant_id FROM raw_materials               WHERE id = p_id)
        WHEN 'raw_material_purchases'      THEN (SELECT restaurant_id FROM raw_material_purchases      WHERE id = p_id)
        WHEN 'raw_material_month_closings' THEN (SELECT restaurant_id FROM raw_material_month_closings WHERE id = p_id)
    END
$$;

CREATE OR REPLACE FUNCTION push_apply_materials(p_restaurant uuid, p_device uuid, p_entry jsonb)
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
    -- raw_materials
    v_name    text;
    v_unit    text;
    v_active  boolean;
    -- raw_material_purchases
    v_rm      uuid;
    v_qty     double precision;
    v_ucost   bigint;
    v_total   bigint;
    v_supplier text;
    v_pdate   timestamptz;
    v_note    text;
    v_old_pdate timestamptz;
    v_same    boolean;
    -- raw_material_month_closings
    v_period  date;
    v_status  text;
    v_closed_at timestamptz;
BEGIN
    IF t NOT IN ('raw_materials', 'raw_material_purchases', 'raw_material_month_closings') THEN
        RETURN jsonb_build_object('status', 'error', 'code', 'not_implemented',
            'message', 'push_apply_materials does not apply ' || t);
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

        -- Read the payload into variables (typed, so a bad value is an invalid_value, never a half write).
        IF t = 'raw_materials' THEN
            v_name   := push_pl_text(pl, 'name');
            v_unit   := coalesce(push_pl_text(pl, 'unit'), 'unit');
            v_active := coalesce(push_pl_bool(pl, 'is_active'), true);
        ELSIF t = 'raw_material_purchases' THEN
            v_rm       := push_pl_uuid(pl, 'raw_material_id');
            v_qty      := push_pl_double(pl, 'quantity');
            v_ucost    := push_pl_bigint(pl, 'unit_cost');
            v_total    := push_pl_bigint(pl, 'total_cost');
            v_supplier := push_pl_text(pl, 'supplier');
            v_pdate    := push_pl_ts(pl, 'purchase_date');
            v_note     := push_pl_text(pl, 'note');
            IF v_rm IS NULL OR v_qty IS NULL OR v_ucost IS NULL OR v_total IS NULL OR v_pdate IS NULL THEN
                RAISE EXCEPTION 'raw_material_id, quantity, unit_cost, total_cost and purchase_date are required'
                    USING ERRCODE = '22023';
            END IF;
        ELSE
            v_period    := push_pl_text(pl, 'period_month')::date;
            v_status    := push_pl_text(pl, 'status');
            v_closed_at := push_pl_ts(pl, 'closed_at');
        END IF;

        -- Who owns this id, and how new is it? (row lock, like 017)
        IF t = 'raw_materials' THEN
            SELECT restaurant_id, updated_at INTO v_rest, v_stored
              FROM raw_materials WHERE id = v_id FOR UPDATE;
        ELSIF t = 'raw_material_purchases' THEN
            SELECT restaurant_id, updated_at, purchase_date INTO v_rest, v_stored, v_old_pdate
              FROM raw_material_purchases WHERE id = v_id FOR UPDATE;
        ELSE
            SELECT restaurant_id, updated_at INTO v_rest, v_stored
              FROM raw_material_month_closings WHERE id = v_id FOR UPDATE;
        END IF;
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

        IF t = 'raw_material_purchases' THEN
            -- The material must exist in THIS restaurant (push the material first).
            IF NOT EXISTS (SELECT 1 FROM raw_materials m WHERE m.id = v_rm AND m.restaurant_id = p_restaurant) THEN
                RETURN jsonb_build_object('status', 'error', 'code', 'unknown_material',
                    'message', 'raw_material_id does not exist in this restaurant (push the material first)');
            END IF;

            -- Exact replay first (see header): a retried, already applied entry is never a month_closed error.
            IF v_found THEN
                SELECT EXISTS (
                    SELECT 1 FROM raw_material_purchases p
                    WHERE p.id = v_id AND p.restaurant_id = p_restaurant
                      AND (p.device_id, p.raw_material_id, p.quantity, p.unit_cost, p.total_cost, p.supplier,
                           p.purchase_date, p.note, p.created_at, p.updated_at, p.deleted_at)
                          IS NOT DISTINCT FROM
                          (v_dev, v_rm, v_qty, v_ucost, v_total, v_supplier,
                           v_pdate, v_note, v_created, v_upd, v_deleted)
                ) INTO v_same;
                IF v_same THEN
                    RETURN jsonb_build_object('status', 'ignored', 'code', 'already_applied',
                        'message', 'the stored row already equals this entry (replay)');
                END IF;
            END IF;

            -- THE RULE (P2-18): the new date's month, and the stored date's month when changing a row.
            IF push_month_is_closed(p_restaurant, v_pdate)
               OR (v_found AND push_month_is_closed(p_restaurant, v_old_pdate)) THEN
                RETURN jsonb_build_object('status', 'error', 'code', 'month_closed',
                    'message', CASE WHEN v_found
                                    THEN 'cannot modify raw-material purchases in a closed month'
                                    ELSE 'raw-material month is closed; reopen before recording purchases' END);
            END IF;
        END IF;

        IF t = 'raw_materials' THEN
            INSERT INTO raw_materials (id, restaurant_id, device_id, name, unit, is_active,
                                       created_at, updated_at, deleted_at)
            VALUES (v_id, p_restaurant, v_dev, v_name, v_unit, v_active, v_created, v_upd, v_deleted)
            ON CONFLICT (id) DO UPDATE SET
                device_id = EXCLUDED.device_id, name = EXCLUDED.name, unit = EXCLUDED.unit,
                is_active = EXCLUDED.is_active, created_at = EXCLUDED.created_at,
                updated_at = EXCLUDED.updated_at, deleted_at = EXCLUDED.deleted_at
            WHERE raw_materials.restaurant_id = EXCLUDED.restaurant_id AND
                  (raw_materials.device_id, raw_materials.name, raw_materials.unit, raw_materials.is_active,
                   raw_materials.created_at, raw_materials.updated_at, raw_materials.deleted_at)
                  IS DISTINCT FROM
                  (EXCLUDED.device_id, EXCLUDED.name, EXCLUDED.unit, EXCLUDED.is_active,
                   EXCLUDED.created_at, EXCLUDED.updated_at, EXCLUDED.deleted_at);

        ELSIF t = 'raw_material_purchases' THEN
            INSERT INTO raw_material_purchases (id, restaurant_id, device_id, raw_material_id, quantity, unit_cost,
                                                total_cost, supplier, purchase_date, note,
                                                created_at, updated_at, deleted_at)
            VALUES (v_id, p_restaurant, v_dev, v_rm, v_qty, v_ucost, v_total, v_supplier, v_pdate, v_note,
                    v_created, v_upd, v_deleted)
            ON CONFLICT (id) DO UPDATE SET
                device_id = EXCLUDED.device_id, raw_material_id = EXCLUDED.raw_material_id,
                quantity = EXCLUDED.quantity, unit_cost = EXCLUDED.unit_cost, total_cost = EXCLUDED.total_cost,
                supplier = EXCLUDED.supplier, purchase_date = EXCLUDED.purchase_date, note = EXCLUDED.note,
                created_at = EXCLUDED.created_at, updated_at = EXCLUDED.updated_at, deleted_at = EXCLUDED.deleted_at
            WHERE raw_material_purchases.restaurant_id = EXCLUDED.restaurant_id AND
                  (raw_material_purchases.device_id, raw_material_purchases.raw_material_id,
                   raw_material_purchases.quantity, raw_material_purchases.unit_cost,
                   raw_material_purchases.total_cost, raw_material_purchases.supplier,
                   raw_material_purchases.purchase_date, raw_material_purchases.note,
                   raw_material_purchases.created_at, raw_material_purchases.updated_at,
                   raw_material_purchases.deleted_at)
                  IS DISTINCT FROM
                  (EXCLUDED.device_id, EXCLUDED.raw_material_id, EXCLUDED.quantity, EXCLUDED.unit_cost,
                   EXCLUDED.total_cost, EXCLUDED.supplier, EXCLUDED.purchase_date, EXCLUDED.note,
                   EXCLUDED.created_at, EXCLUDED.updated_at, EXCLUDED.deleted_at);

        ELSE  -- raw_material_month_closings (header only; lines and audit come later)
            INSERT INTO raw_material_month_closings (id, restaurant_id, device_id, period_month, status,
                                                     created_at, updated_at, closed_at, deleted_at)
            VALUES (v_id, p_restaurant, v_dev, v_period, v_status, v_created, v_upd, v_closed_at, v_deleted)
            ON CONFLICT (id) DO UPDATE SET
                device_id = EXCLUDED.device_id, period_month = EXCLUDED.period_month, status = EXCLUDED.status,
                created_at = EXCLUDED.created_at, updated_at = EXCLUDED.updated_at,
                closed_at = EXCLUDED.closed_at, deleted_at = EXCLUDED.deleted_at
            WHERE raw_material_month_closings.restaurant_id = EXCLUDED.restaurant_id AND
                  (raw_material_month_closings.device_id, raw_material_month_closings.period_month,
                   raw_material_month_closings.status, raw_material_month_closings.created_at,
                   raw_material_month_closings.updated_at, raw_material_month_closings.closed_at,
                   raw_material_month_closings.deleted_at)
                  IS DISTINCT FROM
                  (EXCLUDED.device_id, EXCLUDED.period_month, EXCLUDED.status, EXCLUDED.created_at,
                   EXCLUDED.updated_at, EXCLUDED.closed_at, EXCLUDED.deleted_at);
        END IF;

        -- 1 = inserted or changed, 0 = the stored row already equals the payload.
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

-- The dispatcher: same signature as before, so push_changes (017) is untouched.
-- Next groups (users/settings, expenses, sales...) add one more branch here.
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
    END IF;
    RETURN jsonb_build_object('status', 'error', 'code', 'not_implemented',
        'message', 'push_changes does not apply ' || t || ' yet');
END;
$$;

REVOKE ALL ON FUNCTION push_pl_double(jsonb, text)                       FROM PUBLIC;
REVOKE ALL ON FUNCTION push_month_is_closed(uuid, timestamptz)           FROM PUBLIC;
REVOKE ALL ON FUNCTION push_row_restaurant(text, uuid)                   FROM PUBLIC;
REVOKE ALL ON FUNCTION push_apply_materials(uuid, uuid, jsonb)           FROM PUBLIC;
REVOKE ALL ON FUNCTION push_apply_master(uuid, uuid, jsonb)              FROM PUBLIC;
REVOKE ALL ON FUNCTION push_apply_entry(uuid, uuid, jsonb)               FROM PUBLIC;

INSERT INTO schema_version (version, name) VALUES (18, '018_closed_month_rule')
ON CONFLICT (version) DO NOTHING;
