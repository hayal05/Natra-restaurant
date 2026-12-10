-- NATRA cloud backup role `natra_backup` (P5-12). NOT part of the numbered 001-027
-- chain on purpose: it changes no table, function or schema version, and it must be
-- re-run after any migration that adds a table.
--
-- Why a separate role: `natra_app` (the desktop app) can read no table, so it cannot
-- run pg_dump, and the owner account must never be stored on a backup machine. This
-- role can only READ: it cannot write, create, drop or call any NATRA function.
--
-- Run as the database OWNER (the role that ran 001-027), with psql, giving the
-- password on the command line so it never lives in a file or in the zip:
--   psql -v ON_ERROR_STOP=1 -v backup_password='<long random one>' -f postgres/ops/backup_role.sql
-- Without -v backup_password the role is created NOLOGIN; set it by hand later with
--   ALTER ROLE natra_backup LOGIN PASSWORD '...';
-- Safe to run again: an existing role keeps its password; the grants are repeatable.
-- Test: psql -v ON_ERROR_STOP=1 -f postgres/ops/backup_role_test.sql   (not executed in chat)
-- Uses psql meta-commands (\if, \gexec): run it with psql, not from a SQL tab.

-- 1. Create the role once, with the weakest attributes.
\if :{?backup_password}
SELECT format(
    'CREATE ROLE natra_backup LOGIN PASSWORD %L NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS INHERIT',
    :'backup_password')
WHERE NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'natra_backup')
\gexec
\else
SELECT 'CREATE ROLE natra_backup NOLOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS INHERIT'
WHERE NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'natra_backup')
\gexec
\endif

-- 2. Keep the attributes weak even if the role already existed.
ALTER ROLE natra_backup NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS;

-- 3. May connect; may look names up; may create nothing.
SELECT format('GRANT CONNECT ON DATABASE %I TO natra_backup', current_database())
\gexec
REVOKE CREATE ON SCHEMA public FROM natra_backup;
GRANT  USAGE  ON SCHEMA public TO natra_backup;

-- 4. Read-only on every table and sequence that exists now (pg_dump reads sequence values).
GRANT SELECT ON ALL TABLES    IN SCHEMA public TO natra_backup;
GRANT SELECT ON ALL SEQUENCES IN SCHEMA public TO natra_backup;

-- 5. The licensing schema lives in the same database, so a full dump needs it too.
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM pg_namespace WHERE nspname = 'licensing') THEN
        EXECUTE 'REVOKE CREATE ON SCHEMA licensing FROM natra_backup';
        EXECUTE 'GRANT USAGE ON SCHEMA licensing TO natra_backup';
        EXECUTE 'GRANT SELECT ON ALL TABLES IN SCHEMA licensing TO natra_backup';
        EXECUTE 'GRANT SELECT ON ALL SEQUENCES IN SCHEMA licensing TO natra_backup';
    END IF;
END $$;

-- 6. Tables the owner creates later are readable too (re-run this file anyway after a
--    migration, to be sure; default privileges only cover the role that runs this file).
ALTER DEFAULT PRIVILEGES IN SCHEMA public GRANT SELECT ON TABLES    TO natra_backup;
ALTER DEFAULT PRIVILEGES IN SCHEMA public GRANT SELECT ON SEQUENCES TO natra_backup;
