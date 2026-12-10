-- Test for postgres/011_licensing_role.sql (P2-11). Run as the owner or a
-- superuser after 001-011. Rolled back. On a hosted service run once first:
--   GRANT natra_licensing TO <owner role>;   (and the same for natra_app)
-- so SET ROLE works. Revoke those memberships afterwards if you like; the
-- test only needs them while it runs.
-- Run: psql -v ON_ERROR_STOP=1 -f postgres/tests/011_licensing_role_test.sql
BEGIN;

-- 1. Attributes and separation.
DO $$
DECLARE r pg_roles%ROWTYPE;
BEGIN
    SELECT * INTO r FROM pg_roles WHERE rolname = 'natra_licensing';
    IF NOT FOUND THEN RAISE EXCEPTION 'role natra_licensing does not exist'; END IF;
    IF r.rolsuper OR r.rolcreatedb OR r.rolcreaterole OR r.rolreplication OR r.rolbypassrls THEN
        RAISE EXCEPTION 'natra_licensing has an elevated attribute';
    END IF;
    IF pg_has_role('natra_licensing', 'natra_app', 'MEMBER') OR pg_has_role('natra_app', 'natra_licensing', 'MEMBER') THEN
        RAISE EXCEPTION 'roles are members of each other';
    END IF;
    IF has_schema_privilege('natra_licensing', 'public', 'USAGE') OR has_schema_privilege('natra_licensing', 'public', 'CREATE') THEN
        RAISE EXCEPTION 'natra_licensing has rights on schema public';
    END IF;
    IF NOT has_schema_privilege('natra_licensing', 'licensing', 'USAGE') THEN RAISE EXCEPTION 'no USAGE on licensing'; END IF;
    IF has_schema_privilege('natra_licensing', 'licensing', 'CREATE') THEN RAISE EXCEPTION 'natra_licensing can CREATE in licensing'; END IF;
    IF has_schema_privilege('natra_app', 'licensing', 'USAGE') OR has_schema_privilege('natra_app', 'licensing', 'CREATE') THEN
        RAISE EXCEPTION 'natra_app has rights on schema licensing';
    END IF;
    IF has_schema_privilege('public', 'licensing', 'USAGE') THEN RAISE EXCEPTION 'PUBLIC has USAGE on licensing'; END IF;
    IF NOT has_schema_privilege('natra_app', 'public', 'USAGE') THEN RAISE EXCEPTION 'natra_app lost USAGE on public'; END IF;
END $$;

-- 2. No privilege on any restaurant table, sequence or function.
DO $$
DECLARE t record; bad text := '';
BEGIN
    FOR t IN SELECT c.oid, c.relname, c.relkind FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
             WHERE n.nspname = 'public' AND c.relkind IN ('r', 'S') LOOP
        IF t.relkind = 'r' AND has_table_privilege('natra_licensing', t.oid, 'SELECT, INSERT, UPDATE, DELETE, TRUNCATE, REFERENCES, TRIGGER') THEN
            bad := bad || t.relname || ' '; END IF;
        IF t.relkind = 'S' AND has_sequence_privilege('natra_licensing', t.oid, 'USAGE, SELECT, UPDATE') THEN
            bad := bad || t.relname || ' '; END IF;
    END LOOP;
    IF bad <> '' THEN RAISE EXCEPTION 'natra_licensing has rights on: %', bad; END IF;
    IF has_function_privilege('natra_licensing', 'schema_version()', 'EXECUTE') THEN
        RAISE EXCEPTION 'natra_licensing can run schema_version()';
    END IF;
END $$;

-- 3. Real attempts as natra_licensing are refused (42501).
SET LOCAL ROLE natra_licensing;
DO $$
DECLARE s text; refused int := 0;
    stmts text[] := ARRAY[
        'SELECT * FROM public.sales',
        'SELECT * FROM sales',
        'INSERT INTO public.sales (id, restaurant_id, waiter_id) VALUES (gen_random_uuid(), gen_random_uuid(), gen_random_uuid())',
        'UPDATE public.items SET name = ''x''',
        'DELETE FROM public.users',
        'DROP TABLE public.sales',
        'TRUNCATE public.change_log',
        'SELECT public.schema_version()',
        'CREATE TABLE licensing.probe (id int)',
        'CREATE TABLE public.probe (id int)'];
BEGIN
    FOREACH s IN ARRAY stmts LOOP
        BEGIN
            EXECUTE s;
            RAISE EXCEPTION 'natra_licensing was allowed: %', s;
        EXCEPTION WHEN insufficient_privilege OR undefined_table THEN refused := refused + 1;   -- unqualified names: no USAGE on schema public
        END;
    END LOOP;
    IF refused <> array_length(stmts, 1) THEN RAISE EXCEPTION 'only % refused', refused; END IF;
END $$;
RESET ROLE;

-- 4. natra_app cannot reach the licensing schema either.
SET LOCAL ROLE natra_app;
DO $$
BEGIN
    BEGIN
        EXECUTE 'CREATE TABLE licensing.probe (id int)';
        RAISE EXCEPTION 'natra_app created a table in licensing';
    EXCEPTION WHEN insufficient_privilege THEN NULL;
    END;
    IF schema_version() < 11 THEN RAISE EXCEPTION 'natra_app lost schema_version()'; END IF;
END $$;
RESET ROLE;

DO $$ BEGIN RAISE NOTICE '011_licensing_role_test: all checks passed'; END $$;
ROLLBACK;
