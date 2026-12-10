-- NATRA cloud schema, step 14 (P2-14): pushes are IDEMPOTENT.
-- Replaces push_apply_entry from 013 (same signature). Run after 013, in order:
--   psql -v ON_ERROR_STOP=1 -f postgres/014_push_idempotent.sql
-- Test: psql -v ON_ERROR_STOP=1 -f postgres/tests/014_push_idempotent_test.sql
-- Never re-run 013 after 014 (it would put the older function back).
--
-- THE RULE
--   An entry whose payload leaves the stored row exactly as it is changes NOTHING
--   (no tuple is written) and answers  status "ignored", code "already_applied".
--   So a client that resends a batch (lost response, retry after a timeout, outbox
--   row not yet marked) gets the same final data, and P2-15 can log only entries
--   whose status is "applied" without ever logging a replay.
--   The operation key is the content itself: table + record id (UUID) + the full
--   snapshot incl. updated_at. A plain `queue_id` is device-local and not part of it.
--   Same timestamp but different content is NOT a replay: it is a tie, the later
--   entry wins (013 rule). Older than stored stays "ignored"/"older_than_server".
--   "ignored" is not an error: the client may mark the outbox row as synced for
--   both ignored codes.
--
-- Same function as in 013, plus idempotency (see header). Same signature, push_changes untouched.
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
        v_dev := coalesce(push_pl_uuid(pl, 'device_id'), p_device);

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
            WHERE (waiters.device_id, waiters.full_name, waiters.phone, waiters.profile_photo, waiters.is_active,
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
            WHERE (categories.device_id, categories.name, categories.description,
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
            WHERE (items.device_id, items.category_id, items.name, items.type, items.purchase_cost,
                   items.selling_price, items.is_active, items.created_at, items.updated_at, items.deleted_at)
                  IS DISTINCT FROM
                  (EXCLUDED.device_id, EXCLUDED.category_id, EXCLUDED.name, EXCLUDED.type, EXCLUDED.purchase_cost,
                   EXCLUDED.selling_price, EXCLUDED.is_active, EXCLUDED.created_at, EXCLUDED.updated_at,
                   EXCLUDED.deleted_at);
        END IF;

        -- Row count of the upsert above: 1 = inserted or changed, 0 = the stored row already equals the payload.
        GET DIAGNOSTICS v_n = ROW_COUNT;
        IF v_n = 0 THEN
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

REVOKE ALL ON FUNCTION push_apply_entry(uuid, uuid, jsonb) FROM PUBLIC;

INSERT INTO schema_version (version, name) VALUES (14, '014_push_idempotent')
ON CONFLICT (version) DO NOTHING;
