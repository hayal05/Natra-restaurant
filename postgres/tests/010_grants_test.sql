-- Test for postgres/010_grants.sql (P2-10). Run as the owner/superuser after
-- 001-010 (same SET ROLE requirement as the 009 test). Rolled back.
-- Run: psql -v ON_ERROR_STOP=1 -f postgres/tests/010_grants_test.sql
BEGIN;

-- 1. Catalog check: only the three allowed names are executable by natra_app,
--    and nothing is executable by PUBLIC.
DO $$
DECLARE f record; bad text := '';
BEGIN
    FOR f IN SELECT p.oid, p.oid::regprocedure AS sig, p.proname
             FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace
             WHERE n.nspname = 'public' AND p.prokind = 'f' LOOP
        IF has_function_privilege('public', f.oid, 'EXECUTE') THEN bad := bad || f.sig || ' (PUBLIC) '; END IF;
        IF has_function_privilege('natra_app', f.oid, 'EXECUTE')
           <> (f.proname IN ('push_changes', 'pull_changes', 'schema_version', 'license_status', 'compact_change_log', 'storage_usage')) THEN
            bad := bad || f.sig || ' (natra_app) ';
        END IF;
    END LOOP;
    IF bad <> '' THEN RAISE EXCEPTION 'wrong function privileges: %', bad; END IF;
    IF NOT has_function_privilege('natra_app', 'schema_version()', 'EXECUTE') THEN
        RAISE EXCEPTION 'natra_app cannot run schema_version()';
    END IF;
END $$;

-- 2. As natra_app: the function works, direct table access does not.
SET LOCAL ROLE natra_app;
DO $$
DECLARE v integer; s text; refused int := 0;
    stmts text[] := ARRAY[
        'INSERT INTO restaurants (id) VALUES (gen_random_uuid())',
        'INSERT INTO change_log (restaurant_id, table_name, record_id, op, payload) VALUES (gen_random_uuid(), ''waiters'', ''x'', ''insert'', ''{}'')',
        'SELECT count(*) FROM schema_version',
        'DELETE FROM devices',
        'DROP TABLE restaurants'];
BEGIN
    v := schema_version();
    IF v < 10 THEN RAISE EXCEPTION 'schema_version() = %, expected >= 10', v; END IF;
    FOREACH s IN ARRAY stmts LOOP
        BEGIN
            EXECUTE s;
            RAISE EXCEPTION 'natra_app was allowed: %', s;
        EXCEPTION WHEN insufficient_privilege THEN refused := refused + 1;
        END;
    END LOOP;
    IF refused <> array_length(stmts, 1) THEN RAISE EXCEPTION 'only % refused', refused; END IF;
END $$;
RESET ROLE;

-- 3. A helper function added later is NOT callable by the app after a re-run.
CREATE FUNCTION natra_probe_helper() RETURNS int LANGUAGE sql AS 'SELECT 1';
GRANT EXECUTE ON FUNCTION natra_probe_helper() TO natra_app;   -- somebody grants by mistake
\i postgres/010_grants.sql
DO $$
BEGIN
    IF has_function_privilege('natra_app', 'natra_probe_helper()', 'EXECUTE') THEN
        RAISE EXCEPTION 're-running 010_grants.sql did not revoke the stray grant';
    END IF;
    RAISE NOTICE '010_grants_test: all checks passed';
END $$;

ROLLBACK;
