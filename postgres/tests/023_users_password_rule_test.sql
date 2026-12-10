-- Test for postgres/023_users_password_rule.sql (P2-23). Owner/superuser, after 001-023. Rolled back.
-- Run: psql -v ON_ERROR_STOP=1 -f postgres/tests/023_users_password_rule_test.sql
-- On a hosted service run `GRANT natra_app TO <owner role>;` once first (needed by the SET ROLE at the end).
BEGIN;

CREATE FUNCTION pg_temp.push1(r text, d text, tbl text, op text, id text, pl jsonb) RETURNS jsonb
LANGUAGE sql AS $$
    SELECT push_changes(jsonb_build_object('restaurant_id', r, 'device_id', d, 'entries',
        jsonb_build_array(jsonb_build_object('table_name', tbl, 'operation', op, 'record_id', id,
            'payload', jsonb_build_object('id', id) || pl))))->'results'->0
$$;

-- a well-formed bcrypt-looking hash: 7 prefix characters + 53 filler characters = 60
CREATE FUNCTION pg_temp.h(c text) RETURNS text LANGUAGE sql AS $$ SELECT '$2b$12$' || repeat(c, 53) $$;

DO $$
DECLARE
    r1 constant text := '11111111-1111-4111-8111-111111111111';
    r2 constant text := '22222222-2222-4222-8222-222222222222';
    a1 constant text := 'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa';
    b2 constant text := 'bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb';
    u1 constant text := 'c1000000-0000-4000-8000-000000000001';
    u2 constant text := 'c1000000-0000-4000-8000-000000000002';
    u9 constant text := 'c2000000-0000-4000-8000-000000000009';
    res jsonb; n int; seq0 bigint; hash_now text;
BEGIN
    -- 1. the guard trigger exists (BEFORE UPDATE, row level)
    IF NOT EXISTS (SELECT 1 FROM pg_trigger WHERE tgrelid = 'public.users'::regclass AND tgname = 'trg_users_password_guard'
                   AND (tgtype & 1) = 1 AND (tgtype & 2) = 2 AND (tgtype & 16) = 16) THEN
        RAISE EXCEPTION '1 trigger missing or not BEFORE UPDATE FOR EACH ROW';
    END IF;

    -- 2. create a user through push_changes (any valid hash is fine on creation)
    res := pg_temp.push1(r1, a1, 'users', 'insert', u1, jsonb_build_object('username', 'owner', 'password_hash', pg_temp.h('a'),
        'full_name', 'Owner', 'role', 'admin', 'is_active', 1, 'created_at', '2026-12-08 07:00:00', 'updated_at', '2026-12-08 07:00:00'));
    IF res->>'status' <> 'applied' THEN RAISE EXCEPTION '2a: %', res; END IF;
    IF (SELECT password_hash FROM users WHERE id = u1::uuid) <> pg_temp.h('a') THEN RAISE EXCEPTION '2b hash not stored'; END IF;
    IF (SELECT payload->>'password_hash' FROM change_log WHERE restaurant_id = r1::uuid AND table_name = 'users' AND record_id = u1)
       <> pg_temp.h('a') THEN RAISE EXCEPTION '2c hash must travel in change_log'; END IF;

    -- 3. a DIRECT update of the hash is refused (42501), other columns and an unchanged hash are fine
    BEGIN
        UPDATE users SET password_hash = pg_temp.h('z') WHERE id = u1::uuid;
        RAISE EXCEPTION '3a direct password update was allowed';
    EXCEPTION WHEN insufficient_privilege THEN NULL;
    END;
    UPDATE users SET full_name = 'Owner B' WHERE id = u1::uuid;
    GET DIAGNOSTICS n = ROW_COUNT;
    IF n <> 1 THEN RAISE EXCEPTION '3b update of full_name affected % rows', n; END IF;
    UPDATE users SET password_hash = password_hash WHERE id = u1::uuid;   -- same value: not a change
    GET DIAGNOSTICS n = ROW_COUNT;
    IF n <> 1 THEN RAISE EXCEPTION '3c same-value update affected % rows', n; END IF;
    IF (SELECT password_hash FROM users WHERE id = u1::uuid) <> pg_temp.h('a') THEN RAISE EXCEPTION '3d hash changed'; END IF;
    UPDATE users SET full_name = 'Owner' WHERE id = u1::uuid;

    -- 4. a password change through the function with a newer updated_at is applied, logged, and the gate closes again
    res := pg_temp.push1(r1, a1, 'users', 'update', u1, jsonb_build_object('username', 'owner', 'password_hash', pg_temp.h('b'),
        'full_name', 'Owner', 'role', 'admin', 'is_active', 1, 'created_at', '2026-12-08 07:00:00', 'updated_at', '2026-12-08 09:00:00'));
    IF res->>'status' <> 'applied' THEN RAISE EXCEPTION '4a: %', res; END IF;
    IF (SELECT password_hash FROM users WHERE id = u1::uuid) <> pg_temp.h('b') THEN RAISE EXCEPTION '4b new hash not stored'; END IF;
    IF (SELECT count(*) FROM change_log WHERE restaurant_id = r1::uuid AND table_name = 'users' AND record_id = u1) <> 2 THEN
        RAISE EXCEPTION '4c expected 2 log rows';
    END IF;
    BEGIN
        UPDATE users SET password_hash = pg_temp.h('y') WHERE id = u1::uuid;
        RAISE EXCEPTION '4d gate stayed open after the function';
    EXCEPTION WHEN insufficient_privilege THEN NULL;
    END;
    IF current_setting('natra.password_change', true) IS DISTINCT FROM 'off' THEN RAISE EXCEPTION '4e flag not reset'; END IF;

    -- 5. a tie (same updated_at) with a different hash is refused, nothing written or logged
    SELECT max(seq) INTO seq0 FROM change_log;
    res := pg_temp.push1(r1, a1, 'users', 'update', u1, jsonb_build_object('username', 'owner', 'password_hash', pg_temp.h('c'),
        'full_name', 'Owner', 'role', 'admin', 'is_active', 1, 'created_at', '2026-12-08 07:00:00', 'updated_at', '2026-12-08 09:00:00'));
    IF res->>'code' <> 'password_change_not_allowed' OR res->>'status' <> 'error' THEN RAISE EXCEPTION '5a: %', res; END IF;
    IF (SELECT password_hash FROM users WHERE id = u1::uuid) <> pg_temp.h('b') THEN RAISE EXCEPTION '5b hash changed on a tie'; END IF;
    IF (SELECT max(seq) FROM change_log) IS DISTINCT FROM seq0 THEN RAISE EXCEPTION '5c refused entry was logged'; END IF;

    -- 6. an older entry with another hash is ignored (generic last write wins)
    res := pg_temp.push1(r1, a1, 'users', 'update', u1, jsonb_build_object('username', 'owner', 'password_hash', pg_temp.h('d'),
        'full_name', 'Owner', 'role', 'admin', 'is_active', 1, 'created_at', '2026-12-08 07:00:00', 'updated_at', '2026-12-08 08:00:00'));
    IF res->>'status' <> 'ignored' OR res->>'code' <> 'older_than_server' THEN RAISE EXCEPTION '6a: %', res; END IF;
    IF (SELECT password_hash FROM users WHERE id = u1::uuid) <> pg_temp.h('b') THEN RAISE EXCEPTION '6b hash changed by an old entry'; END IF;

    -- 7. a hash that is not bcrypt is refused, and the error never repeats it; missing hash is invalid_value
    res := pg_temp.push1(r1, a1, 'users', 'update', u1, jsonb_build_object('username', 'owner', 'password_hash', 'MySecret123',
        'full_name', 'Owner', 'role', 'admin', 'is_active', 1, 'updated_at', '2026-12-08 10:00:00'));
    IF res->>'code' <> 'invalid_password_hash' THEN RAISE EXCEPTION '7a plain text: %', res; END IF;
    IF res::text LIKE '%MySecret123%' THEN RAISE EXCEPTION '7b the message repeats the value'; END IF;
    res := pg_temp.push1(r1, a1, 'users', 'update', u1, jsonb_build_object('username', 'owner', 'password_hash', '$2b$12$short',
        'full_name', 'Owner', 'role', 'admin', 'is_active', 1, 'updated_at', '2026-12-08 10:00:00'));
    IF res->>'code' <> 'invalid_password_hash' THEN RAISE EXCEPTION '7c short: %', res; END IF;
    res := pg_temp.push1(r1, a1, 'users', 'update', u1, jsonb_build_object('username', 'owner', 'password_hash', 'x' || repeat('a', 59),
        'full_name', 'Owner', 'role', 'admin', 'is_active', 1, 'updated_at', '2026-12-08 10:00:00'));
    IF res->>'code' <> 'invalid_password_hash' THEN RAISE EXCEPTION '7d bad prefix, right length: %', res; END IF;
    res := pg_temp.push1(r1, a1, 'users', 'update', u1, jsonb_build_object('username', 'owner',
        'full_name', 'Owner', 'role', 'admin', 'is_active', 1, 'updated_at', '2026-12-08 10:00:00'));
    IF res->>'code' <> 'invalid_value' THEN RAISE EXCEPTION '7e missing hash: %', res; END IF;
    IF (SELECT password_hash FROM users WHERE id = u1::uuid) <> pg_temp.h('b') THEN RAISE EXCEPTION '7f hash changed'; END IF;

    -- 8. exact replay of the applied password change
    res := pg_temp.push1(r1, a1, 'users', 'update', u1, jsonb_build_object('username', 'owner', 'password_hash', pg_temp.h('b'),
        'full_name', 'Owner', 'role', 'admin', 'is_active', 1, 'created_at', '2026-12-08 07:00:00', 'updated_at', '2026-12-08 09:00:00'));
    IF res->>'status' <> 'ignored' OR res->>'code' <> 'already_applied' THEN RAISE EXCEPTION '8: %', res; END IF;

    -- 9. a change that does not touch the hash (name, role, is_active) is a normal update
    res := pg_temp.push1(r1, a1, 'users', 'update', u1, jsonb_build_object('username', 'owner', 'password_hash', pg_temp.h('b'),
        'full_name', 'Owner Two', 'role', 'admin', 'is_active', 0, 'created_at', '2026-12-08 07:00:00', 'updated_at', '2026-12-08 11:00:00'));
    IF res->>'status' <> 'applied' THEN RAISE EXCEPTION '9a: %', res; END IF;
    IF (SELECT full_name FROM users WHERE id = u1::uuid) <> 'Owner Two' OR (SELECT is_active FROM users WHERE id = u1::uuid) THEN
        RAISE EXCEPTION '9b';
    END IF;
    -- same timestamp, other fields, SAME hash: the generic tie rule still applies (later wins)
    res := pg_temp.push1(r1, a1, 'users', 'update', u1, jsonb_build_object('username', 'owner', 'password_hash', pg_temp.h('b'),
        'full_name', 'Owner Three', 'role', 'admin', 'is_active', 1, 'created_at', '2026-12-08 07:00:00', 'updated_at', '2026-12-08 11:00:00'));
    IF res->>'status' <> 'applied' THEN RAISE EXCEPTION '9c: %', res; END IF;

    -- 10. a second live user with the same username in the same restaurant is a unique_conflict;
    --     the same username in another restaurant is fine
    res := pg_temp.push1(r1, a1, 'users', 'insert', u2, jsonb_build_object('username', 'owner', 'password_hash', pg_temp.h('e'),
        'full_name', 'Copy', 'role', 'staff', 'updated_at', '2026-12-08 12:00:00'));
    IF res->>'code' <> 'unique_conflict' THEN RAISE EXCEPTION '10a: %', res; END IF;
    IF EXISTS (SELECT 1 FROM users WHERE id = u2::uuid) THEN RAISE EXCEPTION '10b conflicting user was stored'; END IF;
    res := pg_temp.push1(r2, b2, 'users', 'insert', u9, jsonb_build_object('username', 'owner', 'password_hash', pg_temp.h('f'),
        'full_name', 'Other Owner', 'role', 'admin', 'updated_at', '2026-12-08 12:00:00'));
    IF res->>'status' <> 'applied' THEN RAISE EXCEPTION '10c: %', res; END IF;

    -- 11. restaurant 2 cannot overwrite or take over restaurant 1's account, nor reset its password
    SELECT password_hash INTO hash_now FROM users WHERE id = u1::uuid;
    res := pg_temp.push1(r2, b2, 'users', 'update', u1, jsonb_build_object('username', 'owner', 'password_hash', pg_temp.h('q'),
        'full_name', 'Hacker', 'role', 'admin', 'updated_at', '2027-01-01 00:00:00'));
    IF res->>'code' <> 'id_belongs_to_other_restaurant' THEN RAISE EXCEPTION '11a: %', res; END IF;
    IF (SELECT password_hash FROM users WHERE id = u1::uuid) <> hash_now OR (SELECT full_name FROM users WHERE id = u1::uuid) = 'Hacker' THEN
        RAISE EXCEPTION '11b row of restaurant 1 changed';
    END IF;
    IF (SELECT password_hash FROM users WHERE id = u9::uuid) <> pg_temp.h('f') THEN RAISE EXCEPTION '11c restaurant 2 hash changed'; END IF;

    -- 12. a delete entry cannot change the hash; with the same hash it only sets deleted_at (row stays)
    res := pg_temp.push1(r1, a1, 'users', 'delete', u1, jsonb_build_object('username', 'owner', 'password_hash', pg_temp.h('g'),
        'full_name', 'Owner Three', 'role', 'admin', 'is_active', 1, 'created_at', '2026-12-08 07:00:00',
        'updated_at', '2026-12-09 07:00:00', 'deleted_at', '2026-12-09 07:00:00'));
    IF res->>'code' <> 'password_change_not_allowed' THEN RAISE EXCEPTION '12a: %', res; END IF;
    IF (SELECT deleted_at FROM users WHERE id = u1::uuid) IS NOT NULL THEN RAISE EXCEPTION '12b deleted by a refused entry'; END IF;
    res := pg_temp.push1(r1, a1, 'users', 'delete', u1, jsonb_build_object('username', 'owner', 'password_hash', pg_temp.h('b'),
        'full_name', 'Owner Three', 'role', 'admin', 'is_active', 1, 'created_at', '2026-12-08 07:00:00',
        'updated_at', '2026-12-09 07:00:00', 'deleted_at', '2026-12-09 07:00:00'));
    IF res->>'status' <> 'applied' THEN RAISE EXCEPTION '12c: %', res; END IF;
    IF (SELECT deleted_at FROM users WHERE id = u1::uuid) IS NULL THEN RAISE EXCEPTION '12d deleted_at not set'; END IF;
    res := pg_temp.push1(r1, a1, 'users', 'delete', u1, jsonb_build_object('username', 'owner', 'password_hash', pg_temp.h('b'),
        'full_name', 'Owner Three', 'role', 'admin', 'is_active', 1));   -- no updated_at at all
    IF res->>'code' <> 'invalid_value' THEN RAISE EXCEPTION '12e: %', res; END IF;

    -- 13. change_log holds exactly the applied entries: restaurant 1: create, password change, 2 profile edits, delete = 5;
    --     restaurant 2: 1. Refused and ignored entries are absent.
    IF (SELECT count(*) FROM change_log WHERE restaurant_id = r1::uuid AND table_name = 'users') <> 5 THEN
        RAISE EXCEPTION '13a restaurant 1 users log has % rows', (SELECT count(*) FROM change_log WHERE restaurant_id = r1::uuid AND table_name = 'users');
    END IF;
    IF (SELECT count(*) FROM change_log WHERE restaurant_id = r2::uuid AND table_name = 'users') <> 1 THEN RAISE EXCEPTION '13b'; END IF;

    -- 14. the dispatcher still answers not_implemented for the tables that have no apply yet
    res := pg_temp.push1(r1, a1, 'raw_material_closing_audit', 'insert', 'e1000000-0000-4000-8000-000000000001',
        jsonb_build_object('updated_at', '2026-12-08 08:00:00'));
    IF res->>'code' <> 'not_implemented' THEN RAISE EXCEPTION '14: %', res; END IF;

    -- 15. the sales rule that looks users up now finds a synced user (019 `unknown_user` is satisfied)
    IF NOT EXISTS (SELECT 1 FROM users WHERE id = u9::uuid AND restaurant_id = r2::uuid) THEN RAISE EXCEPTION '15'; END IF;

    IF schema_version() < 23 THEN RAISE EXCEPTION 'schema_version() < 23'; END IF;
END $$;

SET LOCAL ROLE natra_app;
DO $$
DECLARE s text; refused int := 0;
BEGIN
    FOREACH s IN ARRAY ARRAY['UPDATE users SET password_hash = ''x''', 'SELECT password_hash FROM users',
                             'SELECT push_apply_users(gen_random_uuid(), gen_random_uuid(), ''{}''::jsonb)',
                             'SELECT users_password_guard()'] LOOP
        BEGIN EXECUTE s; RAISE EXCEPTION 'natra_app was allowed: %', s;
        EXCEPTION WHEN insufficient_privilege THEN refused := refused + 1; END;
    END LOOP;
    IF refused <> 4 THEN RAISE EXCEPTION 'only % of 4 refused', refused; END IF;
END $$;
RESET ROLE;

DO $$ BEGIN RAISE NOTICE '023_users_password_rule_test: all checks passed'; END $$;
ROLLBACK;
