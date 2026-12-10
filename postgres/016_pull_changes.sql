-- NATRA cloud schema, step 16 (P2-16): pull_changes, the read side of sync.
-- A device asks: "give me everything for my restaurant after change_log seq N".
-- Run after 015, in order:  psql -v ON_ERROR_STOP=1 -f postgres/016_pull_changes.sql
-- Test: psql -v ON_ERROR_STOP=1 -f postgres/tests/016_pull_changes_test.sql
-- The file grants EXECUTE on pull_changes to natra_app itself (re-running
-- 010_grants.sql afterwards is harmless and gives the same result).
--
-- SIGNATURE
--   pull_changes(p_restaurant_id uuid, p_device_id uuid, p_since bigint,
--                p_limit int DEFAULT 500, p_include_own boolean DEFAULT false) RETURNS jsonb
--   (the restaurant and the device must be named: the shared-account model has no
--    per-restaurant database login, see DECISIONS.)
-- OUTPUT
--   failure: {"ok": false, "error": <code>, "message": <text>}; nothing is changed.
--     Codes: invalid_restaurant_id, invalid_device_id, invalid_since (null or < 0),
--     invalid_limit (not 1..1000), unknown_restaurant (no restaurants row: nothing was
--     ever pushed), device_belongs_to_other_restaurant.
--   success: {"ok": true, "restaurant_id", "device_id", "since", "next_cursor",
--     "has_more", "latest_seq", "count", "changes": [{"seq", "table_name", "record_id",
--     "op", "payload", "device_id", "created_at"}]} in seq order.
-- PAGING (read this before writing the client)
--   A page SCANS the next p_limit log rows of the restaurant. With p_include_own = false
--   (default) the caller's own changes are scanned but not returned, so a page can hold
--   fewer than p_limit changes, even zero. The client must therefore ALWAYS continue with
--   since = next_cursor while has_more is true, and only stop when has_more is false.
--   next_cursor = the last seq scanned (= since if the page was empty). A device applies the
--   returned changes (last write wins, same rules as the app) and stores next_cursor.
-- WHY NO LOCK
--   Pushes serialise per restaurant and commit in seq order (006 warning, 012/015), and one
--   SELECT sees one consistent snapshot, so a puller can never read seq 11 and miss a
--   later-visible 10.
-- EFFECTS
--   The device is registered like in push_changes (a new device joining an existing
--   restaurant pulls before it ever pushes) and last_seen_at is refreshed. last_cursor
--   becomes the highest p_since it ever sent (it confirms what the device already has), so
--   retention (P5-09) never purges past the slowest device.

CREATE OR REPLACE FUNCTION pull_changes(
    p_restaurant_id uuid,
    p_device_id     uuid,
    p_since         bigint,
    p_limit         int     DEFAULT 500,
    p_include_own   boolean DEFAULT false)
RETURNS jsonb
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
DECLARE
    v_existing uuid;
    v_next     bigint;
    v_changes  jsonb;
    v_more     boolean;
    v_latest   bigint;
BEGIN
    IF p_restaurant_id IS NULL THEN
        RETURN jsonb_build_object('ok', false, 'error', 'invalid_restaurant_id', 'message', 'restaurant_id is required');
    END IF;
    IF p_device_id IS NULL THEN
        RETURN jsonb_build_object('ok', false, 'error', 'invalid_device_id', 'message', 'device_id is required');
    END IF;
    IF p_since IS NULL OR p_since < 0 THEN
        RETURN jsonb_build_object('ok', false, 'error', 'invalid_since', 'message', 'since must be 0 or more');
    END IF;
    IF p_limit IS NULL OR p_limit < 1 OR p_limit > 1000 THEN
        RETURN jsonb_build_object('ok', false, 'error', 'invalid_limit', 'message', 'limit must be 1 to 1000');
    END IF;
    IF NOT EXISTS (SELECT 1 FROM restaurants WHERE id = p_restaurant_id) THEN
        RETURN jsonb_build_object('ok', false, 'error', 'unknown_restaurant', 'message', 'no data has been pushed for this restaurant');
    END IF;

    SELECT d.restaurant_id INTO v_existing FROM devices d WHERE d.id = p_device_id;
    IF FOUND AND v_existing <> p_restaurant_id THEN
        RETURN jsonb_build_object('ok', false, 'error', 'device_belongs_to_other_restaurant',
                                  'message', 'this device is registered to another restaurant');
    END IF;

    INSERT INTO devices (id, restaurant_id, last_cursor) VALUES (p_device_id, p_restaurant_id, p_since)
    ON CONFLICT (id) DO UPDATE
        SET last_seen_at = now(), last_cursor = greatest(devices.last_cursor, EXCLUDED.last_cursor)
        WHERE devices.restaurant_id = EXCLUDED.restaurant_id;

    -- Scan one page (all devices), then return the part the caller wants.
    WITH page AS (
        SELECT c.* FROM change_log c
        WHERE c.restaurant_id = p_restaurant_id AND c.seq > p_since
        ORDER BY c.seq
        LIMIT p_limit)
    SELECT coalesce(max(seq), p_since),
           coalesce(jsonb_agg(jsonb_build_object(
               'seq', seq, 'table_name', table_name, 'record_id', record_id, 'op', op,
               'payload', payload, 'device_id', device_id, 'created_at', created_at) ORDER BY seq)
               FILTER (WHERE p_include_own OR device_id IS DISTINCT FROM p_device_id), '[]'::jsonb)
    INTO v_next, v_changes
    FROM page;

    SELECT EXISTS (SELECT 1 FROM change_log WHERE restaurant_id = p_restaurant_id AND seq > v_next) INTO v_more;
    SELECT coalesce(max(seq), 0) INTO v_latest FROM change_log WHERE restaurant_id = p_restaurant_id;

    RETURN jsonb_build_object(
        'ok', true, 'restaurant_id', p_restaurant_id, 'device_id', p_device_id, 'since', p_since,
        'next_cursor', v_next, 'has_more', v_more, 'latest_seq', v_latest,
        'count', jsonb_array_length(v_changes), 'changes', v_changes);
END;
$$;

REVOKE ALL ON FUNCTION pull_changes(uuid, uuid, bigint, int, boolean) FROM PUBLIC;
GRANT  EXECUTE ON FUNCTION pull_changes(uuid, uuid, bigint, int, boolean) TO natra_app;

COMMENT ON FUNCTION pull_changes(uuid, uuid, bigint, int, boolean) IS 'Changes of one restaurant after a seq cursor, in order, paged; registers the device.';

INSERT INTO schema_version (version, name) VALUES (16, '016_pull_changes')
ON CONFLICT (version) DO NOTHING;
