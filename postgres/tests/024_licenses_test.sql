-- Test for postgres/024_licenses.sql (P2-24). Owner/superuser, after 001-024. Rolled back.
-- Run: psql -v ON_ERROR_STOP=1 -f postgres/tests/024_licenses_test.sql
-- On a hosted service run `GRANT natra_licensing TO <owner role>;` and `GRANT natra_app TO <owner role>;` once first.
BEGIN;

DO $$
DECLARE
    l1 constant uuid := 'a1000000-0000-4000-8000-000000000001';
    l2 constant uuid := 'a1000000-0000-4000-8000-000000000002';
    n int; stmt text; refused int := 0; t1 timestamptz;
BEGIN
    -- 1. the table and its columns exist
    SELECT count(*) INTO n FROM information_schema.columns WHERE table_schema = 'licensing' AND table_name = 'licenses'
        AND column_name IN ('license_id', 'machine_code', 'customer', 'restaurant_id', 'kid', 'license_key', 'issued_at',
                            'expires_at', 'revoked', 'revoked_at', 'revoke_reason', 'issued_by', 'created_at', 'updated_at');
    IF n <> 14 THEN RAISE EXCEPTION '1 expected 14 columns, found %', n; END IF;

    -- 2. valid rows: perpetual and with expiry; defaults (not revoked)
    INSERT INTO licensing.licenses (license_id, machine_code, customer, kid, issued_at)
    VALUES (l1, 'MC-AAAA-BBBB-CCCC', 'Cafe Abel', 'k1', '2026-12-01 08:00:00+00');
    INSERT INTO licensing.licenses (license_id, machine_code, customer, kid, issued_at, expires_at, license_key, issued_by)
    VALUES (l2, 'MC-AAAA-BBBB-CCCC', 'Cafe Abel', 'k1', '2026-12-01 09:00:00+00', '2027-12-01 09:00:00+00', 'abc.def', 'admin');
    IF (SELECT revoked FROM licensing.licenses WHERE license_id = l1) THEN RAISE EXCEPTION '2a default revoked'; END IF;
    IF (SELECT count(*) FROM licensing.licenses WHERE machine_code = 'MC-AAAA-BBBB-CCCC') <> 2 THEN
        RAISE EXCEPTION '2b a renewal (same machine code) must be allowed';
    END IF;

    -- 3. bad rows are refused (check / not null / duplicate id)
    FOREACH stmt IN ARRAY ARRAY[
        $s$INSERT INTO licensing.licenses (license_id, machine_code, customer, kid, issued_at) VALUES ('a1000000-0000-4000-8000-000000000001', 'MC-ZZZZ-ZZZZ', 'X', 'k1', now())$s$,   -- duplicate id
        $s$INSERT INTO licensing.licenses (license_id, machine_code, customer, kid, issued_at) VALUES (md5(random()::text)::uuid, 'short', 'X', 'k1', now())$s$,
        $s$INSERT INTO licensing.licenses (license_id, machine_code, customer, kid, issued_at) VALUES (md5(random()::text)::uuid, ' MC-AAAA-BBBB ', 'X', 'k1', now())$s$,
        $s$INSERT INTO licensing.licenses (license_id, machine_code, customer, kid, issued_at) VALUES (md5(random()::text)::uuid, 'MC-AAAA-BBBB', '   ', 'k1', now())$s$,
        $s$INSERT INTO licensing.licenses (license_id, machine_code, customer, kid, issued_at) VALUES (md5(random()::text)::uuid, 'MC-AAAA-BBBB', 'X', '', now())$s$,
        $s$INSERT INTO licensing.licenses (license_id, machine_code, customer, kid) VALUES (md5(random()::text)::uuid, 'MC-AAAA-BBBB', 'X', 'k1')$s$,
        $s$INSERT INTO licensing.licenses (license_id, machine_code, customer, kid, issued_at, expires_at) VALUES (md5(random()::text)::uuid, 'MC-AAAA-BBBB', 'X', 'k1', '2026-12-01', '2026-12-01')$s$,
        $s$INSERT INTO licensing.licenses (license_id, machine_code, customer, kid, issued_at, revoked) VALUES (md5(random()::text)::uuid, 'MC-AAAA-BBBB', 'X', 'k1', now(), true)$s$,
        $s$INSERT INTO licensing.licenses (license_id, machine_code, customer, kid, issued_at, revoked_at) VALUES (md5(random()::text)::uuid, 'MC-AAAA-BBBB', 'X', 'k1', now(), now())$s$] LOOP
        BEGIN
            EXECUTE stmt;
            RAISE EXCEPTION '3 was allowed: %', stmt;
        EXCEPTION WHEN check_violation OR not_null_violation OR unique_violation THEN refused := refused + 1;
        END;
    END LOOP;
    IF refused <> 9 THEN RAISE EXCEPTION '3 only % of 9 refused', refused; END IF;

    -- 4. revoke = set the flag with its time; updated_at follows the update; the row stays
    SELECT updated_at INTO t1 FROM licensing.licenses WHERE license_id = l1;
    PERFORM pg_sleep(0.01);
    UPDATE licensing.licenses SET revoked = true, revoked_at = '2026-12-09 10:00:00+00', revoke_reason = 'device lost' WHERE license_id = l1;
    IF NOT (SELECT revoked FROM licensing.licenses WHERE license_id = l1) THEN RAISE EXCEPTION '4a'; END IF;
    IF (SELECT updated_at FROM licensing.licenses WHERE license_id = l1) <= t1 THEN RAISE EXCEPTION '4b updated_at did not move'; END IF;
    BEGIN
        UPDATE licensing.licenses SET revoked_at = NULL WHERE license_id = l1;   -- revoked without a time
        RAISE EXCEPTION '4c unpairing allowed';
    EXCEPTION WHEN check_violation THEN NULL;
    END;

    IF schema_version() < 24 THEN RAISE EXCEPTION 'schema_version() < 24'; END IF;
END $$;

-- 5. the website role: may read, insert, update; may not delete, truncate, drop, alter or touch restaurant data
SET LOCAL ROLE natra_licensing;
DO $$
DECLARE s text; refused int := 0; n int;
BEGIN
    INSERT INTO licensing.licenses (license_id, machine_code, customer, kid, issued_at)
    VALUES ('a1000000-0000-4000-8000-000000000003', 'MC-WEB-0001', 'Web Customer', 'k1', '2026-12-09 08:00:00+00');
    UPDATE licensing.licenses SET customer = 'Web Customer 2' WHERE license_id = 'a1000000-0000-4000-8000-000000000003';
    SELECT count(*) INTO n FROM licensing.licenses;
    IF n < 3 THEN RAISE EXCEPTION '5a website role sees % rows', n; END IF;
    FOREACH s IN ARRAY ARRAY['DELETE FROM licensing.licenses', 'TRUNCATE licensing.licenses', 'DROP TABLE licensing.licenses',
                             'ALTER TABLE licensing.licenses ADD COLUMN x int', 'SELECT * FROM public.sales',
                             'SELECT * FROM public.users', 'SELECT schema_version()'] LOOP
        BEGIN EXECUTE s; RAISE EXCEPTION 'natra_licensing was allowed: %', s;
        EXCEPTION WHEN insufficient_privilege OR undefined_table OR undefined_function THEN refused := refused + 1; END;
    END LOOP;
    IF refused <> 7 THEN RAISE EXCEPTION '5b only % of 7 refused', refused; END IF;
END $$;
RESET ROLE;

-- 6. the desktop role has nothing here (not even the schema)
SET LOCAL ROLE natra_app;
DO $$
DECLARE s text; refused int := 0;
BEGIN
    FOREACH s IN ARRAY ARRAY['SELECT * FROM licensing.licenses', 'INSERT INTO licensing.licenses (license_id) VALUES (md5(random()::text)::uuid)',
                             'UPDATE licensing.licenses SET revoked = false'] LOOP
        BEGIN EXECUTE s; RAISE EXCEPTION 'natra_app was allowed: %', s;
        EXCEPTION WHEN insufficient_privilege THEN refused := refused + 1; END;
    END LOOP;
    IF refused <> 3 THEN RAISE EXCEPTION '6 only % of 3 refused', refused; END IF;
END $$;
RESET ROLE;

DO $$ BEGIN RAISE NOTICE '024_licenses_test: all checks passed'; END $$;
ROLLBACK;
