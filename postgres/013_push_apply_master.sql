-- NATRA cloud schema, step 13 (P2-13): push_apply_entry for MASTER DATA
-- (waiters, categories, items) with last-write-wins.
-- Replaces the stub from 012. Every other table still answers `not_implemented`.
--
-- NOTE: 014_push_idempotent.sql replaces push_apply_entry again (replays become no-ops).
-- Never re-run 013 after 014.
--
-- Run as the owner:  psql -v ON_ERROR_STOP=1 -f postgres/013_push_apply_master.sql
-- (after 001-012). Safe to run again (CREATE OR REPLACE). Do NOT run 012 again
-- afterwards: it would put the stub back (run the files in numeric order).
-- Test: psql -v ON_ERROR_STOP=1 -f postgres/tests/013_push_apply_master_test.sql
--
-- WHAT AN ENTRY DOES
--   The payload is a FULL SNAPSHOT of the row (docs/SYNC_PAYLOADS.md, rule 1),
--   so insert and update are the same thing here: upsert the whole row by id.
--   `delete` means "mark deleted" (rule 7): the payload must carry deleted_at.
--   restaurant_id always comes from the batch, never from the payload (012
--   already refused a payload that names another restaurant). device_id comes
--   from the payload, or from the batch when the payload has none.
--
-- LAST WRITE WINS (the rule of the whole sync, plan "conflicts")
--   Compare the entry's updated_at with the stored row's updated_at:
--     entry older than the stored row  -> status "ignored", code
--                                         "older_than_server"; row untouched
--     entry newer or EQUAL             -> applied
--   Equal timestamps: the entry that arrives LATER wins. Pushes are serialised
--   per restaurant by the advisory lock in push_changes, so "later" is a real,
--   single order; it is the same order as the change_log `seq` that P2-15 adds
--   (higher seq wins the tie, device clocks are not trusted for ties).
--   The result therefore never depends on which device is faster, only on the
--   timestamps, and on arrival order only when two timestamps are identical.
--
-- ONE BAD ENTRY NEVER ABORTS THE BATCH
--   Each apply runs in its own sub-transaction (plpgsql EXCEPTION block). A
--   rule violation comes back as that entry's error and the others go on.
--   Codes returned by this function:
--     applied (status)         the row now equals the payload
--     ignored / older_than_server
--     error / id_belongs_to_other_restaurant   the id exists under another restaurant
--     error / unknown_category                 items.category_id not in this restaurant
--     error / unique_conflict                  e.g. a live category with the same name
--     error / invalid_value                    missing/wrong-typed field, CHECK or NOT NULL
--     error / not_implemented                  table not covered yet
--
-- VALUE CONVERSION (payload -> Postgres), see SYNC_PAYLOADS.md rules 3-5
--   booleans: 0/1 (or true/false) -> boolean      money: JSON integer -> bigint
--   times: 'YYYY-MM-DD HH:MM:SS' (UTC, no offset) -> timestamptz, an explicit
--   offset or 'Z' is respected; a bare date means 00:00:00 UTC.

-- Payload readers. Private helpers: not granted to anyone (see the end).
-- Each returns NULL for an absent/null key and raises 22023 for a wrong type.
CREATE OR REPLACE FUNCTION push_pl_text(p jsonb, k text) RETURNS text
LANGUAGE plpgsql STABLE SET search_path = public, pg_temp AS $$
BEGIN
    IF p->k IS NULL OR jsonb_typeof(p->k) = 'null' THEN RETURN NULL; END IF;
    IF jsonb_typeof(p->k) <> 'string' THEN
        RAISE EXCEPTION '% must be a string', k USING ERRCODE = '22023';
    END IF;
    RETURN p->>k;
END;
$$;

CREATE OR REPLACE FUNCTION push_pl_bigint(p jsonb, k text) RETURNS bigint
LANGUAGE plpgsql STABLE SET search_path = public, pg_temp AS $$
BEGIN
    IF p->k IS NULL OR jsonb_typeof(p->k) = 'null' THEN RETURN NULL; END IF;
    IF jsonb_typeof(p->k) <> 'number' THEN
        RAISE EXCEPTION '% must be a number', k USING ERRCODE = '22023';
    END IF;
    -- A fractional value (19.99) fails this cast on purpose: money is integer minor units.
    RETURN (p->>k)::bigint;
END;
$$;

CREATE OR REPLACE FUNCTION push_pl_bool(p jsonb, k text) RETURNS boolean
LANGUAGE plpgsql STABLE SET search_path = public, pg_temp AS $$
BEGIN
    IF p->k IS NULL OR jsonb_typeof(p->k) = 'null' THEN RETURN NULL; END IF;
    IF jsonb_typeof(p->k) = 'boolean' THEN RETURN (p->>k)::boolean; END IF;
    IF jsonb_typeof(p->k) = 'number' AND (p->>k) IN ('0', '1') THEN RETURN (p->>k) = '1'; END IF;
    RAISE EXCEPTION '% must be 0 or 1', k USING ERRCODE = '22023';
END;
$$;

CREATE OR REPLACE FUNCTION push_pl_uuid(p jsonb, k text) RETURNS uuid
LANGUAGE plpgsql STABLE SET search_path = public, pg_temp AS $$
BEGIN
    IF p->k IS NULL OR jsonb_typeof(p->k) = 'null' THEN RETURN NULL; END IF;
    IF jsonb_typeof(p->k) <> 'string' THEN
        RAISE EXCEPTION '% must be a UUID string', k USING ERRCODE = '22023';
    END IF;
    RETURN (p->>k)::uuid;
END;
$$;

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
    END IF;
    RETURN s::timestamptz;                     -- anything else must carry its own offset
END;
$$;

-- The real apply. Same signature as the 012 stub, so push_changes is untouched.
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
                deleted_at = EXCLUDED.deleted_at;

        ELSIF t = 'categories' THEN
            INSERT INTO categories (id, restaurant_id, device_id, name, description,
                                    created_at, updated_at, deleted_at)
            VALUES (v_id, p_restaurant, v_dev, push_pl_text(pl, 'name'), push_pl_text(pl, 'description'),
                    v_created, v_upd, v_deleted)
            ON CONFLICT (id) DO UPDATE SET
                device_id = EXCLUDED.device_id, name = EXCLUDED.name, description = EXCLUDED.description,
                created_at = EXCLUDED.created_at, updated_at = EXCLUDED.updated_at,
                deleted_at = EXCLUDED.deleted_at;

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
                deleted_at = EXCLUDED.deleted_at;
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

-- Privileges: helpers are for push_changes (SECURITY DEFINER) only.
REVOKE ALL ON FUNCTION push_pl_text(jsonb, text)               FROM PUBLIC;
REVOKE ALL ON FUNCTION push_pl_bigint(jsonb, text)             FROM PUBLIC;
REVOKE ALL ON FUNCTION push_pl_bool(jsonb, text)               FROM PUBLIC;
REVOKE ALL ON FUNCTION push_pl_uuid(jsonb, text)               FROM PUBLIC;
REVOKE ALL ON FUNCTION push_pl_ts(jsonb, text)                 FROM PUBLIC;
REVOKE ALL ON FUNCTION push_apply_entry(uuid, uuid, jsonb)     FROM PUBLIC;
-- (natra_app gets nothing on them; 010_grants.sql keeps it that way when re-run.)

INSERT INTO schema_version (version, name) VALUES (13, '013_push_apply_master')
ON CONFLICT (version) DO NOTHING;
