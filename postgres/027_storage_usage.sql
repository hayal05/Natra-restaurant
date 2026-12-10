-- NATRA cloud schema, step 27 (P5-11a): storage_usage(), the numbers behind the "cloud storage is filling up" warning.
-- Run as the owner after 026:  psql -v ON_ERROR_STOP=1 -f postgres/027_storage_usage.sql
-- Test (from the repo root, it re-runs 010): psql -v ON_ERROR_STOP=1 -f postgres/tests/027_storage_usage_test.sql
-- Safe to run again. Only adds one function; the 012-023 order warnings do not apply.
--
-- WHAT IT DOES
--   The hosted database has a size limit (2 GB on the plan this project uses). The desktop app (role natra_app, which
--   has no table rights) cannot measure the database itself, so it asks this function. SECURITY DEFINER with a pinned
--   search_path, so natra_app gets the answer without any right on a table.
--   storage_usage() RETURNS jsonb  (no arguments)
--
-- ANSWER (nothing else is ever returned)
--   {ok: true, database_bytes, change_log_bytes, server_time}
--   database_bytes   pg_database_size(current_database()): everything in THIS database (tables, indexes, TOAST).
--   change_log_bytes pg_total_relation_size of public.change_log (table + indexes + TOAST): the one part that grows
--                    without bound and that compact_change_log (026) can shrink. Part of database_bytes.
--   Both are whole-database numbers shared by every restaurant in it, like the limit itself: no restaurant id, row
--   count, name or any business data is returned, so the function needs no restaurant or device argument.
--
-- THE LIMIT AND THE 70% RULE LIVE IN THE APP, NOT HERE
--   The server does not know the plan. The app holds the limit (2 GB) and warns at 70%, so a plan change is an app
--   constant, not a database change. Two things this number does NOT include: write-ahead log and files of OTHER
--   databases on the same server, which a provider may count against the quota. That is one reason the warning starts
--   at 70% and not at 95%.
--
-- RIGHTS
--   EXECUTE for natra_app only (revoked from PUBLIC). 010 (the repeatable grants file) lists storage_usage next to the
--   other allowed functions, so re-running it keeps the grant. natra_licensing has no USAGE on schema public (011) and
--   cannot call it.

CREATE OR REPLACE FUNCTION storage_usage()
RETURNS jsonb
LANGUAGE sql
SECURITY DEFINER
SET search_path = pg_catalog, pg_temp
AS $$
    SELECT jsonb_build_object(
        'ok',               true,
        'database_bytes',   pg_catalog.pg_database_size(pg_catalog.current_database()),
        'change_log_bytes', pg_catalog.pg_total_relation_size('public.change_log'::pg_catalog.regclass),
        'server_time',      pg_catalog.now());
$$;

REVOKE ALL ON FUNCTION storage_usage() FROM PUBLIC;
GRANT  EXECUTE ON FUNCTION storage_usage() TO natra_app;

COMMENT ON FUNCTION storage_usage() IS 'Size of this database and of change_log in bytes, for the app''s storage warning. No business data.';

INSERT INTO schema_version (version, name) VALUES (27, '027_storage_usage')
ON CONFLICT (version) DO NOTHING;
