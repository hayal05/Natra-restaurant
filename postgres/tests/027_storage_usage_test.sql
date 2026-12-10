-- Test for postgres/027_storage_usage.sql (P5-11a). Owner/superuser, after 001-027. Rolled back.
-- Run from the repo root (it re-runs 010): psql -v ON_ERROR_STOP=1 -f postgres/tests/027_storage_usage_test.sql
-- On a hosted service run `GRANT natra_app TO <owner role>;` and `GRANT natra_licensing TO <owner role>;` once first.
BEGIN;

DO $$
DECLARE r jsonb; k text; allowed text[] := ARRAY['ok', 'database_bytes', 'change_log_bytes', 'server_time'];
        db_before bigint; log_before bigint;
BEGIN
    r := storage_usage();

    -- 1. shape: ok, two whole numbers, a time; nothing else
    IF (r->>'ok')::boolean IS NOT TRUE THEN RAISE EXCEPTION '1a not ok: %', r; END IF;
    FOR k IN SELECT jsonb_object_keys(r) LOOP
        IF NOT (k = ANY (allowed)) THEN RAISE EXCEPTION '1b unexpected key %', k; END IF;
    END LOOP;
    IF (SELECT count(*) FROM jsonb_object_keys(r)) <> 4 THEN RAISE EXCEPTION '1c expected 4 keys: %', r; END IF;
    IF jsonb_typeof(r->'database_bytes') <> 'number' OR jsonb_typeof(r->'change_log_bytes') <> 'number' THEN
        RAISE EXCEPTION '1d sizes are not JSON numbers: %', r;
    END IF;
    IF (r->>'database_bytes') !~ '^[0-9]+$' OR (r->>'change_log_bytes') !~ '^[0-9]+$' THEN
        RAISE EXCEPTION '1e sizes are not whole numbers: %', r;
    END IF;
    IF (r->>'server_time')::timestamptz IS NULL THEN RAISE EXCEPTION '1f no server_time'; END IF;

    -- 2. sane values: the database has at least the schema, change_log is a part of it
    IF (r->>'database_bytes')::bigint < 1000000 THEN RAISE EXCEPTION '2a database suspiciously small: %', r; END IF;
    IF (r->>'change_log_bytes')::bigint < 0 THEN RAISE EXCEPTION '2b negative change_log size: %', r; END IF;
    IF (r->>'change_log_bytes')::bigint > (r->>'database_bytes')::bigint THEN RAISE EXCEPTION '2c change_log larger than the database: %', r; END IF;
    IF (r->>'database_bytes')::bigint <> pg_database_size(current_database()) THEN RAISE EXCEPTION '2d differs from pg_database_size'; END IF;

    -- 3. it measures change_log: adding rows makes that number grow, and never makes it shrink
    db_before := (r->>'database_bytes')::bigint;
    log_before := (r->>'change_log_bytes')::bigint;
    INSERT INTO restaurants (id) VALUES ('c2700000-0000-4000-8000-000000000001');
    INSERT INTO change_log (restaurant_id, table_name, record_id, op, payload)
    SELECT 'c2700000-0000-4000-8000-000000000001', 'waiters', 'w' || g, 'insert',
           jsonb_build_object('id', 'w' || g, 'name', repeat('x', 400))
    FROM generate_series(1, 3000) g;
    r := storage_usage();
    IF (r->>'change_log_bytes')::bigint <= log_before THEN
        RAISE EXCEPTION '3a change_log_bytes did not grow (% -> %)', log_before, r->>'change_log_bytes';
    END IF;
    IF (r->>'database_bytes')::bigint < db_before THEN RAISE EXCEPTION '3b database_bytes shrank'; END IF;

    -- 4. nothing of the data leaks into the answer
    IF r::text ~* 'restaurant|waiter|payload|c2700000' THEN RAISE EXCEPTION '4 leak: %', r; END IF;

    -- 5. security definer with a pinned search_path
    IF NOT EXISTS (SELECT 1 FROM pg_proc WHERE proname = 'storage_usage' AND prosecdef AND proconfig IS NOT NULL
                   AND EXISTS (SELECT 1 FROM unnest(proconfig) c WHERE c LIKE 'search_path=%')) THEN
        RAISE EXCEPTION '5 not SECURITY DEFINER with a pinned search_path';
    END IF;

    -- 6. rights: natra_app yes; PUBLIC and natra_licensing no
    IF NOT has_function_privilege('natra_app', 'storage_usage()', 'EXECUTE') THEN RAISE EXCEPTION '6a natra_app cannot execute'; END IF;
    IF has_function_privilege('natra_licensing', 'storage_usage()', 'EXECUTE') THEN RAISE EXCEPTION '6b natra_licensing can execute'; END IF;
    IF EXISTS (SELECT 1 FROM pg_proc p, aclexplode(coalesce(p.proacl, acldefault('f', p.proowner))) a
               WHERE p.proname = 'storage_usage' AND a.grantee = 0 AND a.privilege_type = 'EXECUTE') THEN
        RAISE EXCEPTION '6c PUBLIC can execute';
    END IF;
END $$;

-- 7. re-running 010 (the repeatable grants file) must keep the grant and still revoke helpers
\i postgres/010_grants.sql

DO $$
BEGIN
    IF NOT has_function_privilege('natra_app', 'storage_usage()', 'EXECUTE') THEN RAISE EXCEPTION '7a 010 removed the grant'; END IF;
    IF has_function_privilege('natra_app', 'push_apply_users(uuid, uuid, jsonb)', 'EXECUTE') THEN RAISE EXCEPTION '7b helper became executable'; END IF;
END $$;

-- 8. as natra_app: the call works, the tables stay out of reach
SET LOCAL ROLE natra_app;
DO $$
DECLARE r jsonb; s text; refused int := 0;
BEGIN
    r := storage_usage();
    IF (r->>'ok')::boolean IS NOT TRUE OR (r->>'database_bytes')::bigint <= 0 THEN RAISE EXCEPTION '8a as natra_app: %', r; END IF;
    FOREACH s IN ARRAY ARRAY['SELECT count(*) FROM change_log', 'SELECT pg_total_relation_size(''public.change_log'')::text FROM change_log LIMIT 1',
                             'DELETE FROM change_log'] LOOP
        BEGIN EXECUTE s; RAISE EXCEPTION 'natra_app was allowed: %', s;
        EXCEPTION WHEN insufficient_privilege THEN refused := refused + 1; END;
    END LOOP;
    IF refused <> 3 THEN RAISE EXCEPTION '8b only % of 3 refused', refused; END IF;
END $$;
RESET ROLE;

-- 9. natra_licensing cannot call it (no USAGE on schema public)
SET LOCAL ROLE natra_licensing;
DO $$
DECLARE r jsonb;
BEGIN
    BEGIN
        r := public.storage_usage();
        RAISE EXCEPTION '9 natra_licensing was allowed: %', r;
    EXCEPTION WHEN insufficient_privilege THEN NULL;
    END;
END $$;
RESET ROLE;

DO $$
BEGIN
    IF schema_version() < 27 THEN RAISE EXCEPTION 'schema_version() < 27'; END IF;
    RAISE NOTICE '027_storage_usage_test: all checks passed';
END $$;
ROLLBACK;
