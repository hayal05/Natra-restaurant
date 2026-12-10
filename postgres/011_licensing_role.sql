-- NATRA cloud schema, step 11 (P2-11): the website/licensing role
-- `natra_licensing` and its own schema `licensing`. The website (license
-- requests, approvals, keys; tasks P2-20+ and W-01..W-24) connects as this
-- role. It must never be able to read or change restaurant data (sales, items,
-- users...), and the desktop role natra_app must never see licensing data.
--
-- Separation, by construction:
--   * website tables will live in schema `licensing` (created here, empty);
--     restaurant tables stay in `public` (001-008, unchanged);
--   * natra_licensing gets USAGE on `licensing` only, NO usage on `public`
--     (so it cannot even name a restaurant table or call a sync function);
--   * natra_app (009/010) gets nothing in `licensing`;
--   * the two roles are not members of each other.
-- Table-level grants for the licensing tables are written WITH those tables
-- (P2-20+); this file only makes the role, the schema and the walls.
--
-- Run as the database OWNER with psql (after 001-010), password on the command
-- line so it never lives in a file or the zip:
--   psql -v ON_ERROR_STOP=1 -v licensing_password='<long random>' -f postgres/011_licensing_role.sql
-- Without -v licensing_password the role is created NOLOGIN; set it by hand:
--   ALTER ROLE natra_licensing LOGIN PASSWORD '...';
-- Safe to run again: an existing role keeps its password.
-- Test: psql -v ON_ERROR_STOP=1 -f postgres/tests/011_licensing_role_test.sql

-- 1. The role, once, with the weakest attributes.
\if :{?licensing_password}
SELECT format(
    'CREATE ROLE natra_licensing LOGIN PASSWORD %L NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS INHERIT',
    :'licensing_password')
WHERE NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'natra_licensing')
\gexec
\else
SELECT 'CREATE ROLE natra_licensing NOLOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS INHERIT'
WHERE NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'natra_licensing')
\gexec
\endif

ALTER ROLE natra_licensing NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS;

-- 2. Keep the two roles apart (no membership in either direction).
DO $$
BEGIN
    IF pg_has_role('natra_licensing', 'natra_app', 'MEMBER') OR pg_has_role('natra_app', 'natra_licensing', 'MEMBER') THEN
        RAISE EXCEPTION 'natra_app and natra_licensing must not be members of each other';
    END IF;
END $$;

-- 3. Schema public: no longer open to everybody. natra_app keeps the explicit
--    USAGE it was given in 009 (it needs it to call the sync functions);
--    natra_licensing never gets it.
REVOKE USAGE ON SCHEMA public FROM PUBLIC;
GRANT  USAGE ON SCHEMA public TO natra_app;
REVOKE ALL   ON SCHEMA public FROM natra_licensing;

-- 4. Schema licensing: owner creates it; natra_licensing may use it but not
--    create in it (tables are made by the owner in P2-20+); nobody else gets in.
CREATE SCHEMA IF NOT EXISTS licensing;
REVOKE ALL ON SCHEMA licensing FROM PUBLIC;
REVOKE ALL ON SCHEMA licensing FROM natra_app;
REVOKE CREATE ON SCHEMA licensing FROM natra_licensing;
GRANT  USAGE ON SCHEMA licensing TO natra_licensing;

-- 5. Nothing is granted automatically on future licensing objects: each table
--    and function gets an explicit grant next to its definition.
ALTER DEFAULT PRIVILEGES IN SCHEMA licensing REVOKE ALL ON TABLES FROM PUBLIC;
ALTER DEFAULT PRIVILEGES IN SCHEMA licensing REVOKE ALL ON SEQUENCES FROM PUBLIC;
ALTER DEFAULT PRIVILEGES IN SCHEMA licensing REVOKE EXECUTE ON FUNCTIONS FROM PUBLIC;

-- 6. No rights on any restaurant table or sequence (explicit, in addition to 3).
REVOKE ALL ON ALL TABLES    IN SCHEMA public FROM natra_licensing;
REVOKE ALL ON ALL SEQUENCES IN SCHEMA public FROM natra_licensing;
REVOKE ALL ON ALL FUNCTIONS IN SCHEMA public FROM natra_licensing;

-- 7. May connect to this database.
SELECT format('GRANT CONNECT ON DATABASE %I TO natra_licensing', current_database())
\gexec

COMMENT ON ROLE   natra_licensing IS 'Website login: licensing schema only; no access to restaurant data.';
COMMENT ON SCHEMA licensing IS 'Website/licensing tables (P2-20+); only natra_licensing and the owner may use it.';

INSERT INTO schema_version (version, name) VALUES (11, '011_licensing_role')
ON CONFLICT (version) DO NOTHING;
