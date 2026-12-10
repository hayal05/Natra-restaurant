-- NATRA cloud schema, step 12 (P2-12): push_changes(batch jsonb), SKELETON.
-- A device sends a batch of its outbox entries; the function checks the shape,
-- registers the restaurant and device, loops the entries and returns one
-- result per entry. It does NOT apply data yet: until P2-13 every well-formed
-- entry comes back as an error (code `not_implemented`), so a client can never
-- mistake this skeleton for a successful sync.
--
-- NOTE: 013_push_apply_master.sql replaces the push_apply_entry stub below. Run the files in
-- numeric order (015 replaces push_changes too) and never re-run 012 after 013 (it would put the stub back).
--
-- Run as the owner:  psql -v ON_ERROR_STOP=1 -f postgres/012_push_changes.sql
-- (after 001-011). Safe to run again (CREATE OR REPLACE).
-- It grants EXECUTE on push_changes(jsonb) to natra_app itself. Re-running
-- 010_grants.sql afterwards is harmless and gives the same result.
-- Test: psql -v ON_ERROR_STOP=1 -f postgres/tests/012_push_changes_test.sql
--
-- INPUT  (jsonb object; keys are the envelope in docs/SYNC_PAYLOADS.md)
--   restaurant_id  uuid string, required
--   device_id      uuid string, required
--   entries        array, required, at most 1000, in push order (may be empty)
--     each entry: table_name (one of the 13 synced tables), operation
--     (insert|update|delete), record_id (uuid string; "1" for settings),
--     payload (full row snapshot, an object), queue_id (optional integer: the
--     device's outbox id, echoed back so it can mark that row).
-- OUTPUT (jsonb object)
--   batch-level failure: {"ok": false, "error": <code>, "message": <text>}.
--     Nothing was written. Codes: invalid_batch, invalid_restaurant_id,
--     invalid_device_id, invalid_entries, batch_too_large,
--     device_belongs_to_other_restaurant.
--   otherwise: {"ok": true, "restaurant_id", "device_id", "count", "errors",
--     "results": [{"index", "queue_id", "status", ...}]}.
--     status: "applied" | "ignored" (already applied, P2-14) | "error" with
--     "code" (invalid_entry | not_implemented | later rule codes) and "message".
--     "ok": true means the batch was processed, not that every entry was
--     applied: the client must read each result.
-- EFFECTS (even for an empty batch): takes a per-restaurant advisory lock
--   (change_log order = commit order, see the CURSOR WARNING in 006), creates
--   the restaurants row on first contact (first_device_id), registers the
--   device or refreshes last_seen_at. A device id that already belongs to
--   another restaurant is refused before anything is written.
-- SECURITY: SECURITY DEFINER with a pinned search_path; natra_app has no table
--   rights, only EXECUTE on this function. Anyone holding the app credential
--   can register a restaurant id: that is the shared-account model (DECISIONS).
--   Cross-restaurant writes are impossible because every row written in P2-13+
--   takes its restaurant_id from the batch and the entry's own restaurant_id
--   must match it (checked here).

-- Helper 1: shape check of one entry. Returns NULL if fine, else the reason.
-- Not granted to anyone (010 keeps it revoked); push_changes runs as owner.
CREATE OR REPLACE FUNCTION push_validate_entry(p_entry jsonb, p_restaurant uuid)
RETURNS text
LANGUAGE plpgsql
SET search_path = public, pg_temp
AS $$
DECLARE
    uuid_re constant text := '^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$';
    tables  constant text[] := ARRAY['settings', 'users', 'waiters', 'categories', 'items',
        'raw_materials', 'raw_material_purchases', 'raw_material_month_closings',
        'raw_material_month_closing_lines', 'raw_material_closing_audit', 'expenses',
        'sales', 'sale_items'];
    t text; op text; rid text; pl jsonb; prid jsonb;
BEGIN
    IF jsonb_typeof(p_entry) IS DISTINCT FROM 'object' THEN RETURN 'entry must be an object'; END IF;

    IF jsonb_typeof(p_entry->'table_name') IS DISTINCT FROM 'string' THEN RETURN 'table_name must be a string'; END IF;
    t := p_entry->>'table_name';
    IF NOT (t = ANY (tables)) THEN RETURN 'unknown table_name'; END IF;

    IF jsonb_typeof(p_entry->'operation') IS DISTINCT FROM 'string' THEN RETURN 'operation must be a string'; END IF;
    op := p_entry->>'operation';
    IF op NOT IN ('insert', 'update', 'delete') THEN RETURN 'operation must be insert, update or delete'; END IF;

    IF jsonb_typeof(p_entry->'record_id') IS DISTINCT FROM 'string' THEN RETURN 'record_id must be a string'; END IF;
    rid := p_entry->>'record_id';
    IF t = 'settings' THEN
        IF rid <> '1' THEN RETURN 'settings record_id must be "1"'; END IF;
    ELSIF rid !~ uuid_re THEN
        RETURN 'record_id must be a UUID';
    END IF;

    IF p_entry ? 'queue_id' AND jsonb_typeof(p_entry->'queue_id') NOT IN ('number', 'null') THEN
        RETURN 'queue_id must be a number';
    END IF;

    pl := p_entry->'payload';
    IF jsonb_typeof(pl) IS DISTINCT FROM 'object' THEN RETURN 'payload must be an object'; END IF;

    IF t = 'settings' THEN
        IF pl->>'id' IS DISTINCT FROM '1' THEN RETURN 'settings payload id must be 1'; END IF;
    ELSIF lower(coalesce(pl->>'id', '')) <> lower(rid) THEN
        RETURN 'payload id does not match record_id';
    END IF;

    -- Tenant guard. A NULL/absent restaurant_id is allowed (old rows are stamped
    -- from the batch); a different one is refused. For settings it is the key.
    prid := pl->'restaurant_id';
    IF prid IS NOT NULL AND jsonb_typeof(prid) <> 'null' THEN
        IF jsonb_typeof(prid) <> 'string' OR lower(pl->>'restaurant_id') <> lower(p_restaurant::text) THEN
            RETURN 'payload restaurant_id does not match the batch';
        END IF;
    ELSIF t = 'settings' THEN
        RETURN 'settings payload needs restaurant_id';
    END IF;

    RETURN NULL;
END;
$$;

-- Helper 2: apply one VALID entry. Skeleton: applies nothing (replaced in
-- P2-13 by the real per-table apply). Returns the entry's result fields.
CREATE OR REPLACE FUNCTION push_apply_entry(p_restaurant uuid, p_device uuid, p_entry jsonb)
RETURNS jsonb
LANGUAGE plpgsql
SET search_path = public, pg_temp
AS $$
BEGIN
    RETURN jsonb_build_object(
        'status',  'error',
        'code',    'not_implemented',
        'message', 'push_changes does not apply entries yet (P2-13)');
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

-- Privileges: only push_changes is callable by the app; helpers are not.
REVOKE ALL ON FUNCTION push_validate_entry(jsonb, uuid)    FROM PUBLIC;
REVOKE ALL ON FUNCTION push_apply_entry(uuid, uuid, jsonb) FROM PUBLIC;
REVOKE ALL ON FUNCTION push_changes(jsonb)                 FROM PUBLIC;
GRANT  EXECUTE ON FUNCTION push_changes(jsonb) TO natra_app;

COMMENT ON FUNCTION push_changes(jsonb) IS 'Apply a device''s outbox batch for one restaurant; returns one result per entry (skeleton until P2-13).';

INSERT INTO schema_version (version, name) VALUES (12, '012_push_changes')
ON CONFLICT (version) DO NOTHING;
