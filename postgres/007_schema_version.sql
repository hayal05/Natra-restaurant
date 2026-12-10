-- NATRA cloud schema, step 7 (P2-07): schema version. The app calls
-- schema_version() before syncing and refuses to talk to a database whose
-- version is lower than it needs (P3), so an old database is never fed
-- payloads it cannot store.
--
-- Run: psql -v ON_ERROR_STOP=1 -f postgres/007_schema_version.sql  (after 001-006)
-- Safe to run again.
-- Test: psql -v ON_ERROR_STOP=1 -f postgres/tests/007_schema_version_test.sql
--
-- RULE: version = the number of the last postgres/NNN_*.sql file applied.
-- Every file from 007 on ends with its own
--   INSERT INTO schema_version (version, name) VALUES (N, '...') ON CONFLICT DO NOTHING;
-- 001-006 are recorded below because this table did not exist when they ran.

CREATE TABLE IF NOT EXISTS schema_version (
    version     integer     PRIMARY KEY CHECK (version > 0),
    name        text        NOT NULL,
    applied_at  timestamptz NOT NULL DEFAULT now()
);

COMMENT ON TABLE schema_version IS 'One row per applied postgres/NNN_*.sql file; version = file number.';

INSERT INTO schema_version (version, name) VALUES
    (1, '001_schema'),
    (2, '002_master_data'),
    (3, '003_materials_expenses'),
    (4, '004_sales_users_settings'),
    (5, '005_indexes'),
    (6, '006_change_log'),
    (7, '007_schema_version')
ON CONFLICT (version) DO NOTHING;

-- Highest applied version (0 if the table is empty). SECURITY DEFINER so the
-- app role can call it with EXECUTE only and no table rights (P2-09/P2-10);
-- search_path is pinned so the definer's rights cannot be hijacked.
CREATE OR REPLACE FUNCTION schema_version()
RETURNS integer
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
    SELECT COALESCE(max(version), 0)::integer FROM public.schema_version;
$$;

-- Functions are executable by PUBLIC by default; close that. The grant to the
-- app role is P2-10.
REVOKE ALL ON FUNCTION schema_version() FROM PUBLIC;

COMMENT ON FUNCTION schema_version() IS 'Highest applied schema file number; the app checks it before syncing.';
