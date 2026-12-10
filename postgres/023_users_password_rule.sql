-- NATRA cloud schema, step 23 (P2-23): the shared account row (users) can only change its password hash
-- through the function.
-- Run as the owner after 022:  psql -v ON_ERROR_STOP=1 -f postgres/023_users_password_rule.sql
-- Test: psql -v ON_ERROR_STOP=1 -f postgres/tests/023_users_password_rule_test.sql
-- Safe to run again. NEVER re-run 017-021 (or 012-015) after 023: they would put the old push_apply_entry /
-- push_row_restaurant back and `users` would answer not_implemented again.
--
-- WHY
--   Every device of a restaurant logs in with the same shared account (users row, bcrypt hash). Whoever can
--   change that hash can lock the owner out or take over every device. Until now the cloud had no apply for
--   `users` at all (not_implemented), so this file adds it, and puts the password rule in the one place that
--   writes the hash.
--
-- THE FUNCTION
--   push_apply_users (private, reached only through push_changes -> push_apply_entry, which natra_app may call).
--   It is the ONLY code path allowed to write users.password_hash after the row exists.
--
-- THE RULES (refused entries: nothing written, nothing logged)
--   1. HASH SHAPE: password_hash must be a bcrypt hash ($2a$/$2b$/$2y$, 60 characters). A plain password, an
--      empty string or any other text is refused: `invalid_password_hash` (the message never repeats the value).
--   2. A CHANGE OF THE HASH of a stored user needs a strictly newer updated_at than the stored row. On a tie the
--      generic last-write-wins rule (later arrival wins) is NOT used for passwords: a tie with a different hash is
--      refused with `password_change_not_allowed`, so a stale or replayed device cannot swap the hash silently.
--      An older entry stays `ignored` / `older_than_server` (generic LWW).
--   3. A `delete` entry (soft delete of the user) cannot change the hash: `password_change_not_allowed`.
--   4. A DIRECT UPDATE of password_hash on the table (psql, a bug, a future function) is refused by the trigger
--      `trg_users_password_guard` (error 42501) unless push_apply_users switched its transaction-local flag
--      `natra.password_change` on for that one statement. Honest limit: a custom setting can be set by anyone who
--      can run SQL, and the owner can also DISABLE the trigger; the real barrier against the application is that
--      natra_app has no table rights (009/010). The trigger stops mistakes and accidental code paths, not the owner.
--   5. Creating a user (first push of an id) may carry any valid hash; there is nothing to protect yet.
--   Everything else follows the other tables: full-snapshot upsert by id, last write wins on updated_at, exact
--   replay = `ignored`/`already_applied`, id of another restaurant refused, same username among live users of one
--   restaurant = `unique_conflict`, missing/typed-wrong values = `invalid_value`. The local lockout columns never
--   travel (SYNC_PAYLOADS.md). The hash is part of change_log.payload on purpose: other devices need it to log in.

CREATE OR REPLACE FUNCTION users_password_guard() RETURNS trigger
LANGUAGE plpgsql
SET search_path = public, pg_temp
AS $$
BEGIN
    IF NEW.password_hash IS DISTINCT FROM OLD.password_hash
       AND coalesce(current_setting('natra.password_change', true), '') <> 'on' THEN
        RAISE EXCEPTION 'users.password_hash can only be changed through push_changes'
            USING ERRCODE = '42501';
    END IF;
    RETURN NEW;
END;
$$;
REVOKE ALL ON FUNCTION users_password_guard() FROM PUBLIC;

DROP TRIGGER IF EXISTS trg_users_password_guard ON users;
CREATE TRIGGER trg_users_password_guard
    BEFORE UPDATE OF password_hash ON users
    FOR EACH ROW EXECUTE FUNCTION users_password_guard();

-- Owner lookup (021) + users. NULL if the id does not exist.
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
        WHEN 'users'                       THEN (SELECT restaurant_id FROM users                       WHERE id = p_id)
    END
$$;

CREATE OR REPLACE FUNCTION push_apply_users(p_restaurant uuid, p_device uuid, p_entry jsonb)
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
    u         users%ROWTYPE;
    v_name    text;
    v_hash    text;
    v_full    text;
    v_role    text;
    v_active  boolean;
BEGIN
    IF t <> 'users' THEN
        RETURN jsonb_build_object('status', 'error', 'code', 'not_implemented',
            'message', 'push_apply_users does not apply ' || t);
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
        v_dev    := push_effective_device(p_restaurant, p_device, pl);
        v_name   := push_pl_text(pl, 'username');
        v_hash   := push_pl_text(pl, 'password_hash');
        v_full   := push_pl_text(pl, 'full_name');
        v_role   := push_pl_text(pl, 'role');
        v_active := coalesce(push_pl_bool(pl, 'is_active'), true);
        IF v_name IS NULL OR v_hash IS NULL OR v_full IS NULL OR v_role IS NULL THEN
            RAISE EXCEPTION 'username, password_hash, full_name and role are required' USING ERRCODE = '22023';
        END IF;

        -- RULE 1: only a bcrypt hash is accepted (never echo the value back).
        IF length(v_hash) <> 60 OR left(v_hash, 4) NOT IN ('$2a$', '$2b$', '$2y$') THEN
            RETURN jsonb_build_object('status', 'error', 'code', 'invalid_password_hash',
                'message', 'password_hash must be a bcrypt hash (60 characters, starting with $2a$, $2b$ or $2y$)');
        END IF;

        SELECT * INTO u FROM users WHERE id = v_id FOR UPDATE;
        v_found := FOUND;
        IF v_found THEN
            IF u.restaurant_id <> p_restaurant THEN
                RETURN jsonb_build_object('status', 'error', 'code', 'id_belongs_to_other_restaurant',
                    'message', 'this id already exists under another restaurant');
            END IF;
            IF v_upd < u.updated_at THEN
                RETURN jsonb_build_object('status', 'ignored', 'code', 'older_than_server',
                    'message', 'the stored row is newer (last write wins)');
            END IF;
        END IF;

        -- Exact replay first: a retried, already applied entry is never turned into an error.
        IF v_found AND (u.device_id, u.username, u.password_hash, u.full_name, u.role, u.is_active, u.created_at,
                        u.updated_at, u.deleted_at)
                       IS NOT DISTINCT FROM
                       (v_dev, v_name, v_hash, v_full, v_role, v_active, v_created, v_upd, v_deleted) THEN
            RETURN jsonb_build_object('status', 'ignored', 'code', 'already_applied',
                'message', 'the stored row already equals this entry (replay)');
        END IF;

        -- RULES 2 and 3: the hash of a stored user changes only with a strictly newer updated_at, never on a delete.
        IF v_found AND u.password_hash <> v_hash THEN
            IF op = 'delete' THEN
                RETURN jsonb_build_object('status', 'error', 'code', 'password_change_not_allowed',
                    'message', 'a delete entry cannot change the password hash');
            END IF;
            IF v_upd = u.updated_at THEN
                RETURN jsonb_build_object('status', 'error', 'code', 'password_change_not_allowed',
                    'message', 'a password change needs a newer updated_at than the stored row');
            END IF;
        END IF;

        -- RULE 4: open the trigger gate for this one statement only, then close it again.
        PERFORM set_config('natra.password_change', 'on', true);
        INSERT INTO users (id, restaurant_id, device_id, username, password_hash, full_name, role, is_active,
                           created_at, updated_at, deleted_at)
        VALUES (v_id, p_restaurant, v_dev, v_name, v_hash, v_full, v_role, v_active, v_created, v_upd, v_deleted)
        ON CONFLICT (id) DO UPDATE SET
            device_id = EXCLUDED.device_id, username = EXCLUDED.username, password_hash = EXCLUDED.password_hash,
            full_name = EXCLUDED.full_name, role = EXCLUDED.role, is_active = EXCLUDED.is_active,
            created_at = EXCLUDED.created_at, updated_at = EXCLUDED.updated_at, deleted_at = EXCLUDED.deleted_at
        WHERE users.restaurant_id = EXCLUDED.restaurant_id AND
              (users.device_id, users.username, users.password_hash, users.full_name, users.role, users.is_active,
               users.created_at, users.updated_at, users.deleted_at)
              IS DISTINCT FROM
              (EXCLUDED.device_id, EXCLUDED.username, EXCLUDED.password_hash, EXCLUDED.full_name, EXCLUDED.role,
               EXCLUDED.is_active, EXCLUDED.created_at, EXCLUDED.updated_at, EXCLUDED.deleted_at);

        GET DIAGNOSTICS v_n = ROW_COUNT;
        PERFORM set_config('natra.password_change', 'off', true);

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

-- Dispatcher (021) + the users branch.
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
    ELSIF t = 'users' THEN
        RETURN push_apply_users(p_restaurant, p_device, p_entry);
    END IF;
    RETURN jsonb_build_object('status', 'error', 'code', 'not_implemented',
        'message', 'push_changes does not apply ' || t || ' yet');
END;
$$;

REVOKE ALL ON FUNCTION push_row_restaurant(text, uuid)          FROM PUBLIC;
REVOKE ALL ON FUNCTION push_apply_users(uuid, uuid, jsonb)      FROM PUBLIC;
REVOKE ALL ON FUNCTION push_apply_entry(uuid, uuid, jsonb)      FROM PUBLIC;

INSERT INTO schema_version (version, name) VALUES (23, '023_users_password_rule')
ON CONFLICT (version) DO NOTHING;
