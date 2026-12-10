-- NATRA cloud schema, step 15 (P2-15): every APPLIED change goes to change_log.
-- Replaces push_changes(jsonb) from 012 (same signature, same grants); the helpers are untouched.
-- Run after 014, in order:  psql -v ON_ERROR_STOP=1 -f postgres/015_change_log_write.sql
-- Test: psql -v ON_ERROR_STOP=1 -f postgres/tests/015_change_log_write_test.sql
-- Never re-run 012 after 015 (it would put the old push_changes back).
--
-- RULES
--   * Only entries with status "applied" are logged. "ignored" (replay or older) and
--     "error" never are, so a retried batch adds no log rows and a rolled-back entry none.
--   * Each logged row gets a new `seq`; the per-restaurant advisory lock taken at the top of
--     push_changes means seq order = commit order within a restaurant (006 CURSOR WARNING).
--   * Entries are logged in batch order, so `seq` follows the device's push order (parents first).
--   * The applied result carries "seq" so the client can see what it produced.
--   * Logged payload = the pushed snapshot + restaurant_id (batch) + device_id (payload or
--     batch) + lower-case id. record_id is lower-case text. op is the pushed operation.
--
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
                                               'device_id', coalesce(v_entry->'payload'->>'device_id', v_device::text));
            IF v_table <> 'settings' THEN
                v_payload := v_payload || jsonb_build_object('id', lower(v_entry->>'record_id'));
            END IF;
            INSERT INTO change_log (restaurant_id, table_name, record_id, op, payload, device_id)
            VALUES (v_restaurant, v_table,
                    CASE WHEN v_table = 'settings' THEN v_entry->>'record_id' ELSE lower(v_entry->>'record_id') END,
                    v_entry->>'operation', v_payload,
                    coalesce(nullif(v_entry->'payload'->>'device_id', '')::uuid, v_device))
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

-- Privileges unchanged: only push_changes is callable by the app.
REVOKE ALL ON FUNCTION push_changes(jsonb) FROM PUBLIC;
GRANT  EXECUTE ON FUNCTION push_changes(jsonb) TO natra_app;

INSERT INTO schema_version (version, name) VALUES (15, '015_change_log_write')
ON CONFLICT (version) DO NOTHING;
