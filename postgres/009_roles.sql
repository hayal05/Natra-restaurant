-- NATRA cloud schema, step 9 (P2-09): the application role `natra_app`.
-- The desktop app connects as this role. It can create nothing, change no
-- table and read no table directly; the only things it will be allowed to do
-- are EXECUTE the sync functions (P2-10). A leaked app credential therefore
-- cannot drop, truncate, edit or dump the restaurant data.
--
-- Run as the database OWNER (the role that ran 001-008; it owns every table),
-- with psql, giving the password on the command line so it never lives in a
-- file or in the zip:
--   psql -v ON_ERROR_STOP=1 -v app_password='<choose a long random one>' -f postgres/009_roles.sql
-- Without -v app_password the role is created NOLOGIN; the owner then sets it
-- by hand:  ALTER ROLE natra_app LOGIN PASSWORD '...';
-- Safe to run again: an existing role keeps its password and login setting
-- (change it with ALTER ROLE, not by editing this file). The privilege
-- statements are repeatable.
-- Test: psql -v ON_ERROR_STOP=1 -f postgres/tests/009_roles_test.sql
--       (run as the owner/superuser; needs the role to exist).
--
-- Uses psql meta-commands (\if, \gexec): run it with psql, not from a SQL tab.

-- 1. Create the role once, with the weakest attributes.
\if :{?app_password}
SELECT format(
    'CREATE ROLE natra_app LOGIN PASSWORD %L NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS INHERIT',
    :'app_password')
WHERE NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'natra_app')
\gexec
\else
SELECT 'CREATE ROLE natra_app NOLOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS INHERIT'
WHERE NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'natra_app')
\gexec
\endif

-- 2. Keep the attributes weak even if the role already existed.
ALTER ROLE natra_app NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS;

-- 3. Schema: it may look names up (needed to call functions) but not create.
--    (PostgreSQL 15+ already withholds CREATE from PUBLIC; older versions do
--    not, so do it explicitly.)
REVOKE CREATE ON SCHEMA public FROM PUBLIC;
REVOKE CREATE ON SCHEMA public FROM natra_app;
GRANT  USAGE  ON SCHEMA public TO natra_app;

-- 4. Tables and sequences: nothing, for PUBLIC and for the app role. (Not
--    owner, so it cannot DROP/ALTER/TRUNCATE either.)
REVOKE ALL ON ALL TABLES    IN SCHEMA public FROM PUBLIC;
REVOKE ALL ON ALL TABLES    IN SCHEMA public FROM natra_app;
REVOKE ALL ON ALL SEQUENCES IN SCHEMA public FROM PUBLIC;
REVOKE ALL ON ALL SEQUENCES IN SCHEMA public FROM natra_app;

-- 5. Future objects made by the owner: functions would be executable by PUBLIC
--    by default; do not allow that. Each function is granted explicitly (P2-10).
ALTER DEFAULT PRIVILEGES IN SCHEMA public REVOKE EXECUTE ON FUNCTIONS FROM PUBLIC;
ALTER DEFAULT PRIVILEGES IN SCHEMA public REVOKE ALL ON TABLES FROM PUBLIC;
ALTER DEFAULT PRIVILEGES IN SCHEMA public REVOKE ALL ON SEQUENCES FROM PUBLIC;

-- 6. The app role may connect to this database.
SELECT format('GRANT CONNECT ON DATABASE %I TO natra_app', current_database())
\gexec

COMMENT ON ROLE natra_app IS 'Desktop app login: no DDL, no table rights; EXECUTE on sync functions only (P2-10).';

INSERT INTO schema_version (version, name) VALUES (9, '009_roles')
ON CONFLICT (version) DO NOTHING;
