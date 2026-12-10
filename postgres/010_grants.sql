-- NATRA cloud schema, step 10 (P2-10): what `natra_app` may run. Only these functions, nothing else:
-- push_changes, pull_changes, schema_version, license_status, compact_change_log, storage_usage.
--
-- Run as the database OWNER:  psql -v ON_ERROR_STOP=1 -f postgres/010_grants.sql
-- (after 001-009; no password or variable needed).
--
-- REPEATABLE ON PURPOSE. push_changes (P2-12) and pull_changes (P2-16) do not
-- exist yet, and GRANT on a missing function is an error, so this file grants
-- by looking functions up by name in the catalog: today it grants
-- schema_version(); after P2-12 and P2-16 create the other two, run this file
-- again (and again after any later change to those functions' signatures)
-- and it grants them too. It is safe to run any number of times.
--
-- It also enforces the opposite direction: every OTHER function in schema
-- public is revoked from PUBLIC and from natra_app, so a helper function added
-- later never becomes callable by the app by accident. Helpers called only
-- from inside push/pull need no grant (SECURITY DEFINER functions run with the
-- owner's rights).
-- Test: psql -v ON_ERROR_STOP=1 -f postgres/tests/010_grants_test.sql

DO $$
DECLARE
    f record;
    allowed constant text[] := ARRAY['push_changes', 'pull_changes', 'schema_version', 'license_status', 'compact_change_log', 'storage_usage'];
BEGIN
    FOR f IN
        SELECT p.oid::regprocedure AS sig, p.proname
        FROM pg_proc p
        JOIN pg_namespace n ON n.oid = p.pronamespace
        WHERE n.nspname = 'public'
          AND p.prokind = 'f'
          -- skip functions that belong to an extension
          AND NOT EXISTS (SELECT 1 FROM pg_depend d
                          WHERE d.objid = p.oid AND d.deptype = 'e')
    LOOP
        EXECUTE format('REVOKE ALL ON FUNCTION %s FROM PUBLIC', f.sig);
        IF f.proname = ANY (allowed) THEN
            EXECUTE format('GRANT EXECUTE ON FUNCTION %s TO natra_app', f.sig);
        ELSE
            EXECUTE format('REVOKE ALL ON FUNCTION %s FROM natra_app', f.sig);
        END IF;
    END LOOP;
END $$;

INSERT INTO schema_version (version, name) VALUES (10, '010_grants')
ON CONFLICT (version) DO NOTHING;
