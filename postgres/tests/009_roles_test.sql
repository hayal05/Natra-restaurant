-- Test for postgres/009_roles.sql (P2-09). Run as the owner or a superuser
-- after 001-009. Runs in a transaction that is rolled back; it switches to
-- natra_app with SET ROLE (the connecting user must be a superuser or a member
-- of natra_app: as owner on a hosted service run once beforehand
--   GRANT natra_app TO <owner role>;  ).
-- Run: psql -v ON_ERROR_STOP=1 -f postgres/tests/009_roles_test.sql
BEGIN;

-- 1. Attributes.
DO $$
DECLARE r pg_roles%ROWTYPE;
BEGIN
    SELECT * INTO r FROM pg_roles WHERE rolname = 'natra_app';
    IF NOT FOUND THEN RAISE EXCEPTION 'role natra_app does not exist'; END IF;
    IF r.rolsuper OR r.rolcreatedb OR r.rolcreaterole OR r.rolreplication OR r.rolbypassrls THEN
        RAISE EXCEPTION 'natra_app has an elevated attribute';
    END IF;
END $$;

-- 2. No privilege of any kind on any table or sequence, and nothing owned.
DO $$
DECLARE t record; bad text := '';
BEGIN
    FOR t IN SELECT c.oid, c.relname, c.relkind, pg_get_userbyid(c.relowner) AS owner
             FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
             WHERE n.nspname = 'public' AND c.relkind IN ('r', 'S') LOOP
        IF t.owner = 'natra_app' THEN bad := bad || t.relname || ' (owned) '; END IF;
        IF t.relkind = 'r' AND has_table_privilege('natra_app', t.oid,
               'SELECT, INSERT, UPDATE, DELETE, TRUNCATE, REFERENCES, TRIGGER') THEN
            bad := bad || t.relname || ' '; END IF;
        IF t.relkind = 'S' AND has_sequence_privilege('natra_app', t.oid, 'USAGE, SELECT, UPDATE') THEN
            bad := bad || t.relname || ' '; END IF;
    END LOOP;
    IF bad <> '' THEN RAISE EXCEPTION 'natra_app has rights on: %', bad; END IF;
    IF has_schema_privilege('natra_app', 'public', 'CREATE') THEN RAISE EXCEPTION 'can CREATE in schema public'; END IF;
    IF NOT has_schema_privilege('natra_app', 'public', 'USAGE') THEN RAISE EXCEPTION 'no USAGE on schema public'; END IF;
END $$;

-- 3. Real attempts as natra_app must all be refused (42501).
SET LOCAL ROLE natra_app;
DO $$
DECLARE s text; refused int := 0;
    stmts text[] := ARRAY[
        'DROP TABLE sales',
        'ALTER TABLE sales ADD COLUMN x int',
        'TRUNCATE sales',
        'CREATE TABLE natra_app_probe (id int)',
        'INSERT INTO sales (id, restaurant_id, waiter_id) VALUES (gen_random_uuid(), gen_random_uuid(), gen_random_uuid())',
        'UPDATE sales SET note = ''x''',
        'DELETE FROM sales',
        'SELECT * FROM sales',
        'SELECT * FROM change_log',
        'DROP TABLE change_log'];
BEGIN
    FOREACH s IN ARRAY stmts LOOP
        BEGIN
            EXECUTE s;
            RAISE EXCEPTION 'natra_app was allowed: %', s;
        EXCEPTION WHEN insufficient_privilege THEN
            refused := refused + 1;
        END;
    END LOOP;
    IF refused <> array_length(stmts, 1) THEN RAISE EXCEPTION 'only % refused', refused; END IF;
END $$;
RESET ROLE;

DO $$ BEGIN RAISE NOTICE '009_roles_test: all checks passed'; END $$;
ROLLBACK;
