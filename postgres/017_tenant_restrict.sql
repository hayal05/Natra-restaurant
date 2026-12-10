-- NATRA cloud schema, step 17 (P2-17): everything is restricted by restaurant_id.
-- Result of the audit of every function in 012-016 (table in docs/TENANT_AUDIT.md).
-- Run after 016, in order:  psql -v ON_ERROR_STOP=1 -f postgres/017_tenant_restrict.sql
-- Test: psql -v ON_ERROR_STOP=1 -f postgres/tests/017_tenant_restrict_test.sql
-- Never re-run 012-015 after 017 (they would put older functions back), and never re-run 017 after 018.
--
-- WHAT THE AUDIT FOUND AND THIS FILE CHANGES
--   1. device_id spoofing. A payload could carry the device_id of ANY device (even of another
--      restaurant). It was stamped on the row and on the change_log row, and pull_changes skips a
--      device's "own" log rows, so a forged id could hide changes from a device. Now:
--      (a) change_log.device_id is ALWAYS the device that pushed (the true source);
--      (b) the row's device_id column and the logged payload keep a payload device_id only if that
--          device is registered to THIS restaurant (or is the pushing device), else the pushing
--          device is stamped (push_effective_device). Old rows written under a device id that never
--          registered (e.g. before a restore) are therefore stamped with the device that uploads them.
--   2. Defence in depth in push_apply_entry: the upsert's DO UPDATE only fires on a row with the same
--      restaurant_id, and if it changed nothing the function re-checks who owns the id. The explicit
--      check before the write (013) already refuses a foreign id; this makes a cross-tenant overwrite
--      impossible even if that check were ever removed or raced.
--   Everything else was already restricted (see the table): the new helpers are below.
--
-- Helper: which restaurant owns this row? NULL if the id does not exist.
CREATE OR REPLACE FUNCTION push_row_restaurant(p_table text, p_id uuid) RETURNS uuid
LANGUAGE sql STABLE SET search_path = public, pg_temp AS $$
    SELECT CASE p_table
        WHEN 'waiters'    THEN (SELECT restaurant_id FROM waiters    WHERE id = p_id)
        WHEN 'categories' THEN (SELECT restaurant_id FROM categories WHERE id = p_id)
        WHEN 'items'      THEN (SELECT restaurant_id FROM items      WHERE id = p_id)
    END
$$;

-- Helper: the device id to stamp for a payload pushed by p_device for p_restaurant.
CREATE OR REPLACE FUNCTION push_effective_device(p_restaurant uuid, p_device uuid, p_payload jsonb) RETURNS uuid
LANGUAGE plpgsql STABLE SET search_path = public, pg_temp AS $$
DECLARE v uuid := push_pl_uuid(p_payload, 'device_id');
BEGIN
    IF v IS NULL OR v = p_device THEN RETURN p_device; END IF;
    IF EXISTS (SELECT 1 FROM devices d WHERE d.id = v AND d.restaurant_id = p_restaurant) THEN RETURN v; END IF;
    RETURN p_device;
END;
$$;

CREATE OR REPLACE FUNCTION push_apply_entry(p_restaurant uuid, p_device uuid, p_entry jsonb)
RETURNS jsonb
LANGUAGE plpgsql
SET search_path = public, pg_temp
AS $$
DECLARE
    t        text  := p_entry->>'table_name';
    op       text  := p_entry->>'operation';
    pl       jsonb := p_entry->'payload';
    v_id     uuid;
    v_upd    timestamptz;
    v_created timestamptz;
    v_deleted timestamptz;
    v_dev    uuid;
    v_cat    uuid;
    v_found  boolean;
    v_rest   uuid;
    v_stored timestamptz;
    v_n      bigint;
BEGIN
    IF t NOT IN ('waiters', 'categories', 'items') THEN
        RETURN jsonb_build_object('status', 'error', 'code', 'not_implemented',
            'message', 'push_changes does not apply ' || t || ' yet (only waiters, categories, items)');
    END IF;

    v_id := (p_entry->>'record_id')::uuid;   -- shape checked by 012; only reached for UUID-keyed tables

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

        -- Who owns this id, and how new is it? (row lock: the restaurant lock already
        -- serialises writers, FOR UPDATE keeps the read and the write together.)
        IF t = 'waiters' THEN
            SELECT restaurant_id, updated_at INTO v_rest, v_stored FROM waiters WHERE id = v_id FOR UPDATE;
        ELSIF t = 'categories' THEN
            SELECT restaurant_id, updated_at INTO v_rest, v_stored FROM categories WHERE id = v_id FOR UPDATE;
        ELSE
            SELECT restaurant_id, updated_at INTO v_rest, v_stored FROM items WHERE id = v_id FOR UPDATE;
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

        IF t = 'waiters' THEN
            INSERT INTO waiters (id, restaurant_id, device_id, full_name, phone, profile_photo,
                                 is_active, created_at, updated_at, deleted_at)
            VALUES (v_id, p_restaurant, v_dev, push_pl_text(pl, 'full_name'), push_pl_text(pl, 'phone'),
                    push_pl_text(pl, 'profile_photo'), coalesce(push_pl_bool(pl, 'is_active'), true),
                    v_created, v_upd, v_deleted)
            ON CONFLICT (id) DO UPDATE SET
                device_id = EXCLUDED.device_id, full_name = EXCLUDED.full_name, phone = EXCLUDED.phone,
                profile_photo = EXCLUDED.profile_photo, is_active = EXCLUDED.is_active,
                created_at = EXCLUDED.created_at, updated_at = EXCLUDED.updated_at,
                deleted_at = EXCLUDED.deleted_at
            WHERE waiters.restaurant_id = EXCLUDED.restaurant_id AND
                  (waiters.device_id, waiters.full_name, waiters.phone, waiters.profile_photo, waiters.is_active,
                   waiters.created_at, waiters.updated_at, waiters.deleted_at)
                  IS DISTINCT FROM
                  (EXCLUDED.device_id, EXCLUDED.full_name, EXCLUDED.phone, EXCLUDED.profile_photo, EXCLUDED.is_active,
                   EXCLUDED.created_at, EXCLUDED.updated_at, EXCLUDED.deleted_at);

        ELSIF t = 'categories' THEN
            INSERT INTO categories (id, restaurant_id, device_id, name, description,
                                    created_at, updated_at, deleted_at)
            VALUES (v_id, p_restaurant, v_dev, push_pl_text(pl, 'name'), push_pl_text(pl, 'description'),
                    v_created, v_upd, v_deleted)
            ON CONFLICT (id) DO UPDATE SET
                device_id = EXCLUDED.device_id, name = EXCLUDED.name, description = EXCLUDED.description,
                created_at = EXCLUDED.created_at, updated_at = EXCLUDED.updated_at,
                deleted_at = EXCLUDED.deleted_at
            WHERE categories.restaurant_id = EXCLUDED.restaurant_id AND
                  (categories.device_id, categories.name, categories.description,
                   categories.created_at, categories.updated_at, categories.deleted_at)
                  IS DISTINCT FROM
                  (EXCLUDED.device_id, EXCLUDED.name, EXCLUDED.description,
                   EXCLUDED.created_at, EXCLUDED.updated_at, EXCLUDED.deleted_at);

        ELSE  -- items
            v_cat := push_pl_uuid(pl, 'category_id');
            IF v_cat IS NOT NULL AND NOT EXISTS (
                   SELECT 1 FROM categories WHERE id = v_cat AND restaurant_id = p_restaurant) THEN
                RETURN jsonb_build_object('status', 'error', 'code', 'unknown_category',
                    'message', 'category_id does not exist in this restaurant (push the category first)');
            END IF;
            INSERT INTO items (id, restaurant_id, device_id, category_id, name, type, purchase_cost,
                               selling_price, is_active, created_at, updated_at, deleted_at)
            VALUES (v_id, p_restaurant, v_dev, v_cat, push_pl_text(pl, 'name'), push_pl_text(pl, 'type'),
                    push_pl_bigint(pl, 'purchase_cost'), push_pl_bigint(pl, 'selling_price'),
                    coalesce(push_pl_bool(pl, 'is_active'), true), v_created, v_upd, v_deleted)
            ON CONFLICT (id) DO UPDATE SET
                device_id = EXCLUDED.device_id, category_id = EXCLUDED.category_id, name = EXCLUDED.name,
                type = EXCLUDED.type, purchase_cost = EXCLUDED.purchase_cost,
                selling_price = EXCLUDED.selling_price, is_active = EXCLUDED.is_active,
                created_at = EXCLUDED.created_at, updated_at = EXCLUDED.updated_at,
                deleted_at = EXCLUDED.deleted_at
            WHERE items.restaurant_id = EXCLUDED.restaurant_id AND
                  (items.device_id, items.category_id, items.name, items.type, items.purchase_cost,
                   items.selling_price, items.is_active, items.created_at, items.updated_at, items.deleted_at)
                  IS DISTINCT FROM
                  (EXCLUDED.device_id, EXCLUDED.category_id, EXCLUDED.name, EXCLUDED.type, EXCLUDED.purchase_cost,
                   EXCLUDED.selling_price, EXCLUDED.is_active, EXCLUDED.created_at, EXCLUDED.updated_at,
                   EXCLUDED.deleted_at);
        END IF;

        -- Row count of the upsert above: 1 = inserted or changed, 0 = the stored row already equals the payload.
        GET DIAGNOSTICS v_n = ROW_COUNT;
        IF v_n = 0 THEN
            IF push_row_restaurant(t, v_id) IS DISTINCT FROM p_restaurant THEN   -- defence in depth, see TENANT_AUDIT.md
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

REVOKE ALL ON FUNCTION push_row_restaurant(text, uuid)                 FROM PUBLIC;
REVOKE ALL ON FUNCTION push_effective_device(uuid, uuid, jsonb)        FROM PUBLIC;
REVOKE ALL ON FUNCTION push_apply_entry(uuid, uuid, jsonb)             FROM PUBLIC;
REVOKE ALL ON FUNCTION push_changes(jsonb)                             FROM PUBLIC;
GRANT  EXECUTE ON FUNCTION push_changes(jsonb) TO natra_app;

INSERT INTO schema_version (version, name) VALUES (17, '017_tenant_restrict')
ON CONFLICT (version) DO NOTHING;
