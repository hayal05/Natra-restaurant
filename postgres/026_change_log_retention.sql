-- NATRA cloud schema, step 26 (P5-10): change_log retention by COMPACTION.
-- Run as the owner after 025:  psql -v ON_ERROR_STOP=1 -f postgres/026_change_log_retention.sql
-- Test (from the repo root, it re-runs 010): psql -v ON_ERROR_STOP=1 -f postgres/tests/026_change_log_retention_test.sql
-- Safe to run again. Only adds an index and one function; the 012-023 order warnings do not apply.
--
-- WHAT IT DOES
--   compact_change_log(p_restaurant_id, p_device_id, p_keep_days DEFAULT 30, p_max_rows DEFAULT 20000) RETURNS jsonb
--   deletes change_log rows of ONE restaurant that are (a) SUPERSEDED, i.e. a later row exists for the same
--   (table_name, record_id), (b) older than p_keep_days, and (c) at or below the safe cursor (below).
--   The newest row of every record is NEVER deleted, so the log always still holds the current snapshot of every
--   record, tombstones (op delete / deleted_at) included.
--
-- WHY COMPACTION AND NOT "DELETE EVERYTHING BELOW THE SLOWEST CURSOR"
--   Every log payload is a FULL row snapshot (SYNC_PAYLOADS.md) and the client applies it by last-write-wins, so
--   the intermediate versions of a record add nothing once a newer snapshot exists. Because the newest snapshot of
--   each record survives:
--     * a NEW device that pulls from seq 0 still builds the complete current state;
--     * a device that was offline for months and pulls from an old cursor still receives the newest snapshot of
--       every record that changed since (it just skips the versions in between), so no full-resync mode and no
--       "cursor too old" error are needed;
--     * a device in the middle of paging is safe (a deleted row is always replaced by a later row it has not read
--       yet, or was already read).
--   Pure "delete below the slowest cursor" would break the first case (new devices could never join again).
--
-- SAFE CURSOR (extra caution, as the plan asks: "once all devices passed a cursor")
--   cutoff = the lowest devices.last_cursor among the restaurant's devices seen in the last 60 days (a device that
--   has not called pull/push for 60 days no longer holds the log back; it stays correct, see above). With no such
--   device the cutoff is 0 and nothing is deleted. A device that is registered but has pulled nothing (cursor 0)
--   keeps the cutoff at 0 until it has pulled.
--
-- WHO MAY CALL IT
--   natra_app (like push/pull), SECURITY DEFINER with a pinned search_path; the caller must name a device that is
--   registered to the same restaurant. It can only remove rows that are already redundant, so a stray call is
--   harmless. It takes NO lock: a row inserted while it runs is newer than anything it checks and is kept.
--   Work is capped by p_max_rows per call (1..100000); `has_more` says to call again.
--
-- ANSWER
--   failure {ok:false, error, message}: invalid_restaurant_id, invalid_device_id, invalid_keep_days (not 1..3650),
--     invalid_max_rows (not 1..100000), unknown_restaurant, unknown_device, device_belongs_to_other_restaurant.
--   success {ok:true, restaurant_id, cutoff_seq, keep_days, deleted, has_more, rows_left}.
--
-- NOT DONE HERE (later): the app calling it on a schedule; compacting old tombstones; the 2 GB monitor (P5-11).

CREATE INDEX IF NOT EXISTS ix_change_log_record
    ON change_log (restaurant_id, table_name, record_id, seq);

CREATE OR REPLACE FUNCTION compact_change_log(
    p_restaurant_id uuid,
    p_device_id     uuid,
    p_keep_days     int DEFAULT 30,
    p_max_rows      int DEFAULT 20000)
RETURNS jsonb
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
DECLARE
    v_device_restaurant uuid;
    v_cutoff  bigint;
    v_deleted bigint;
    v_left    bigint;
BEGIN
    IF p_restaurant_id IS NULL THEN
        RETURN jsonb_build_object('ok', false, 'error', 'invalid_restaurant_id', 'message', 'restaurant_id is required');
    END IF;
    IF p_device_id IS NULL THEN
        RETURN jsonb_build_object('ok', false, 'error', 'invalid_device_id', 'message', 'device_id is required');
    END IF;
    IF p_keep_days IS NULL OR p_keep_days < 1 OR p_keep_days > 3650 THEN
        RETURN jsonb_build_object('ok', false, 'error', 'invalid_keep_days', 'message', 'keep_days must be 1 to 3650');
    END IF;
    IF p_max_rows IS NULL OR p_max_rows < 1 OR p_max_rows > 100000 THEN
        RETURN jsonb_build_object('ok', false, 'error', 'invalid_max_rows', 'message', 'max_rows must be 1 to 100000');
    END IF;
    IF NOT EXISTS (SELECT 1 FROM restaurants WHERE id = p_restaurant_id) THEN
        RETURN jsonb_build_object('ok', false, 'error', 'unknown_restaurant', 'message', 'no data has been pushed for this restaurant');
    END IF;

    SELECT d.restaurant_id INTO v_device_restaurant FROM devices d WHERE d.id = p_device_id;
    IF NOT FOUND THEN
        RETURN jsonb_build_object('ok', false, 'error', 'unknown_device', 'message', 'this device has not synced with this restaurant yet');
    END IF;
    IF v_device_restaurant <> p_restaurant_id THEN
        RETURN jsonb_build_object('ok', false, 'error', 'device_belongs_to_other_restaurant',
                                  'message', 'this device is registered to another restaurant');
    END IF;

    SELECT coalesce(min(d.last_cursor), 0) INTO v_cutoff
    FROM devices d
    WHERE d.restaurant_id = p_restaurant_id
      AND d.last_seen_at > now() - interval '60 days';

    WITH doomed AS (
        SELECT c.seq
        FROM change_log c
        WHERE c.restaurant_id = p_restaurant_id
          AND c.seq <= v_cutoff
          AND c.created_at < now() - make_interval(days => p_keep_days)
          AND EXISTS (SELECT 1 FROM change_log n
                      WHERE n.restaurant_id = c.restaurant_id
                        AND n.table_name    = c.table_name
                        AND n.record_id     = c.record_id
                        AND n.seq           > c.seq)
        ORDER BY c.seq
        LIMIT p_max_rows)
    DELETE FROM change_log WHERE seq IN (SELECT seq FROM doomed);
    GET DIAGNOSTICS v_deleted = ROW_COUNT;

    SELECT count(*) INTO v_left FROM change_log WHERE restaurant_id = p_restaurant_id;

    RETURN jsonb_build_object('ok', true, 'restaurant_id', p_restaurant_id, 'cutoff_seq', v_cutoff,
        'keep_days', p_keep_days, 'deleted', v_deleted, 'has_more', v_deleted = p_max_rows, 'rows_left', v_left);
END;
$$;

REVOKE ALL ON FUNCTION compact_change_log(uuid, uuid, int, int) FROM PUBLIC;
GRANT  EXECUTE ON FUNCTION compact_change_log(uuid, uuid, int, int) TO natra_app;

COMMENT ON FUNCTION compact_change_log(uuid, uuid, int, int) IS 'Retention: deletes superseded, old, already-pulled change_log rows of one restaurant; the newest row of every record is kept.';

INSERT INTO schema_version (version, name) VALUES (26, '026_change_log_retention')
ON CONFLICT (version) DO NOTHING;
