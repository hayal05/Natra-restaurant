-- Test for postgres/ops/backup_role.sql (P5-12). Run as the owner or a superuser after
-- 001-027 and backup_role.sql. Rolled back. NOT executed in chat (no PostgreSQL there).
-- Needs  GRANT natra_backup TO <owner role>;  once on a hosted service (for SET ROLE).
-- Run: psql -v ON_ERROR_STOP=1 -f postgres/ops/backup_role_test.sql
BEGIN;

-- 1. Attributes are the weakest ones.
DO $$
DECLARE r pg_roles%ROWTYPE;
BEGIN
    SELECT * INTO r FROM pg_roles WHERE rolname = 'natra_backup';
    IF NOT FOUND THEN RAISE EXCEPTION 'role natra_backup does not exist'; END IF;
    IF r.rolsuper OR r.rolcreatedb OR r.rolcreaterole OR r.rolreplication OR r.rolbypassrls THEN
        RAISE EXCEPTION 'natra_backup has an elevated attribute';
    END IF;
END $$;

-- 2. SELECT on every table and sequence (public + licensing); nothing else; owns nothing.
DO $$
DECLARE t record; bad text := '';
BEGIN
    FOR t IN SELECT c.oid, c.relname, c.relkind, n.nspname, pg_get_userbyid(c.relowner) AS owner
             FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
             WHERE n.nspname IN ('public', 'licensing') AND c.relkind IN ('r', 'S') LOOP
        IF t.owner = 'natra_backup' THEN bad := bad || t.relname || ' (owned) '; END IF;
        IF t.relkind = 'r' THEN
            IF NOT has_table_privilege('natra_backup', t.oid, 'SELECT') THEN
                bad := bad || t.nspname || '.' || t.relname || ' (cannot read) ';
            END IF;
            IF has_table_privilege('natra_backup', t.oid, 'INSERT, UPDATE, DELETE, TRUNCATE, REFERENCES, TRIGGER') THEN
                bad := bad || t.nspname || '.' || t.relname || ' (can write) ';
            END IF;
        ELSE
            IF NOT has_sequence_privilege('natra_backup', t.oid, 'SELECT') THEN
                bad := bad || t.nspname || '.' || t.relname || ' (cannot read) ';
            END IF;
            IF has_sequence_privilege('natra_backup', t.oid, 'USAGE, UPDATE') THEN
                bad := bad || t.nspname || '.' || t.relname || ' (can advance) ';
            END IF;
        END IF;
    END LOOP;
    IF bad <> '' THEN RAISE EXCEPTION 'natra_backup rights wrong on: %', bad; END IF;
    IF has_schema_privilege('natra_backup', 'public', 'CREATE') THEN RAISE EXCEPTION 'can CREATE in public'; END IF;
END $$;

-- 3. It can call no NATRA function (PUBLIC execute was revoked by 009's default privileges).
DO $$
DECLARE f record; bad text := '';
BEGIN
    FOR f IN SELECT p.oid, p.proname FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace
             WHERE n.nspname = 'public' AND p.prokind = 'f'
               AND p.proname IN ('push_changes', 'pull_changes', 'compact_change_log', 'storage_usage') LOOP
        IF has_function_privilege('natra_backup', f.oid, 'EXECUTE') THEN bad := bad || f.proname || ' '; END IF;
    END LOOP;
    IF bad <> '' THEN RAISE EXCEPTION 'natra_backup can execute: %', bad; END IF;
END $$;

-- 4. Real attempts as natra_backup: reading works, every write is refused (42501).
SET LOCAL ROLE natra_backup;
DO $$
DECLARE n bigint;
BEGIN
    SELECT count(*) INTO n FROM sales;       -- must work
    SELECT count(*) INTO n FROM change_log;  -- must work
    BEGIN DELETE FROM sales;                 RAISE EXCEPTION 'delete was allowed';
    EXCEPTION WHEN insufficient_privilege THEN NULL; END;
    BEGIN UPDATE settings SET restaurant_id = restaurant_id; RAISE EXCEPTION 'update was allowed';
    EXCEPTION WHEN insufficient_privilege THEN NULL; END;
    BEGIN TRUNCATE change_log;               RAISE EXCEPTION 'truncate was allowed';
    EXCEPTION WHEN insufficient_privilege THEN NULL; END;
    BEGIN CREATE TABLE public.zz_backup_probe(x int); RAISE EXCEPTION 'create was allowed';
    EXCEPTION WHEN insufficient_privilege THEN NULL; END;
END $$;
RESET ROLE;

ROLLBACK;
SELECT 'backup_role_test: ok' AS result;
