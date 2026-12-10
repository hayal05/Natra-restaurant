-- Test for postgres/007_schema_version.sql (P2-07). Needs 001-007 applied.
-- Runs in a transaction that is rolled back.
-- Run: psql -v ON_ERROR_STOP=1 -f postgres/tests/007_schema_version_test.sql
BEGIN;

DO $$
DECLARE v integer;
BEGIN
    v := schema_version();
    IF v IS NULL OR v < 7 THEN RAISE EXCEPTION 'schema_version() = %, expected >= 7', v; END IF;
    IF v <> (SELECT max(version) FROM schema_version) THEN RAISE EXCEPTION 'function and table disagree'; END IF;
    -- 1..7 all recorded, no holes.
    IF (SELECT count(*) FROM schema_version WHERE version BETWEEN 1 AND 7) <> 7 THEN
        RAISE EXCEPTION 'versions 1..7 not all recorded';
    END IF;
END $$;

-- A newer file raises the number; re-recording is a no-op; bad versions refused.
INSERT INTO schema_version (version, name) VALUES (9999, 'test_only');
INSERT INTO schema_version (version, name) VALUES (9999, 'test_only') ON CONFLICT DO NOTHING;
DO $$
BEGIN
    IF schema_version() <> 9999 THEN RAISE EXCEPTION 'expected 9999, got %', schema_version(); END IF;
    BEGIN
        INSERT INTO schema_version (version, name) VALUES (0, 'zero');
        RAISE EXCEPTION 'version 0 was accepted';
    EXCEPTION WHEN check_violation THEN NULL;
    END;
END $$;

-- PUBLIC cannot execute it (only owner / granted roles).
DO $$
BEGIN
    IF has_function_privilege('public', 'schema_version()', 'EXECUTE') THEN
        RAISE EXCEPTION 'PUBLIC can still execute schema_version()';
    END IF;
    RAISE NOTICE '007_schema_version_test: all checks passed';
END $$;

ROLLBACK;
