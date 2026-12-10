-- Test for postgres/025_license_status.sql (P2-25). Owner/superuser, after 001-025. Rolled back.
-- Run from the repo root (it re-runs 010): psql -v ON_ERROR_STOP=1 -f postgres/tests/025_license_status_test.sql
-- On a hosted service run `GRANT natra_app TO <owner role>;` and `GRANT natra_licensing TO <owner role>;` once first.
BEGIN;

INSERT INTO licensing.licenses (license_id, machine_code, customer, kid, issued_at, expires_at, revoked, revoked_at, revoke_reason, license_key) VALUES
 ('b1000000-0000-4000-8000-000000000001', 'MC-ACTIVE-0001', 'Perpetual Cafe', 'k1', now() - interval '10 days', NULL, false, NULL, NULL, 'secret.key1'),
 ('b1000000-0000-4000-8000-000000000002', 'MC-ACTIVE-0002', 'Yearly Cafe',    'k1', now() - interval '10 days', now() + interval '1 year', false, NULL, NULL, 'secret.key2'),
 ('b1000000-0000-4000-8000-000000000003', 'MC-EXPIRED-003', 'Old Cafe',      'k1', now() - interval '2 years', now() - interval '1 day', false, NULL, NULL, 'secret.key3'),
 ('b1000000-0000-4000-8000-000000000004', 'MC-REVOKED-004', 'Lost Device',   'k1', now() - interval '10 days', now() + interval '1 year', true, now() - interval '1 hour', 'device lost', 'secret.key4'),
 ('b1000000-0000-4000-8000-000000000005', 'MC-REVOKED-005', 'Revoked+Expired', 'k1', now() - interval '2 years', now() - interval '1 day', true, now() - interval '2 days', 'unpaid', 'secret.key5');

DO $$
DECLARE r jsonb; k text; allowed text[] := ARRAY['ok', 'license_id', 'found', 'status', 'revoked', 'revoked_at', 'expires_at', 'server_time'];
BEGIN
    -- 1. the four known states
    r := license_status('b1000000-0000-4000-8000-000000000001');
    IF r->>'status' <> 'active' OR (r->>'revoked')::boolean OR NOT (r->>'found')::boolean OR NOT (r->>'ok')::boolean OR r->'expires_at' <> 'null'::jsonb THEN
        RAISE EXCEPTION '1a perpetual: %', r;
    END IF;
    r := license_status('b1000000-0000-4000-8000-000000000002');
    IF r->>'status' <> 'active' OR r->'expires_at' = 'null'::jsonb THEN RAISE EXCEPTION '1b yearly: %', r; END IF;
    r := license_status('b1000000-0000-4000-8000-000000000003');
    IF r->>'status' <> 'expired' OR (r->>'revoked')::boolean THEN RAISE EXCEPTION '1c expired: %', r; END IF;
    r := license_status('b1000000-0000-4000-8000-000000000004');
    IF r->>'status' <> 'revoked' OR NOT (r->>'revoked')::boolean OR r->'revoked_at' = 'null'::jsonb THEN RAISE EXCEPTION '1d revoked: %', r; END IF;
    r := license_status('b1000000-0000-4000-8000-000000000005');
    IF r->>'status' <> 'revoked' THEN RAISE EXCEPTION '1e revoked wins over expired: %', r; END IF;

    -- 2. unknown id: found false, status unknown, revoked is JSON null (not false); NULL argument
    r := license_status('b1000000-0000-4000-8000-0000000000ff');
    IF r->>'status' <> 'unknown' OR (r->>'found')::boolean OR NOT (r->>'ok')::boolean OR r->'revoked' <> 'null'::jsonb THEN RAISE EXCEPTION '2a unknown: %', r; END IF;
    r := license_status(NULL);
    IF (r->>'ok')::boolean OR r->>'error' <> 'invalid_license_id' THEN RAISE EXCEPTION '2b null: %', r; END IF;

    -- 3. nothing but the status fields ever leaves: no machine code, customer, key, issuer or reason
    FOR r IN SELECT license_status(l.license_id) FROM licensing.licenses l LOOP
        FOR k IN SELECT jsonb_object_keys(r) LOOP
            IF NOT (k = ANY (allowed)) THEN RAISE EXCEPTION '3a unexpected key %', k; END IF;
        END LOOP;
        IF r::text ~* 'secret\.key|MC-|Cafe|device lost|unpaid' THEN RAISE EXCEPTION '3b leak: %', r; END IF;
    END LOOP;

    -- 4. security definer with a pinned search_path
    IF NOT EXISTS (SELECT 1 FROM pg_proc WHERE proname = 'license_status' AND prosecdef AND proconfig IS NOT NULL
                   AND EXISTS (SELECT 1 FROM unnest(proconfig) c WHERE c LIKE 'search_path=%')) THEN
        RAISE EXCEPTION '4 not SECURITY DEFINER with a pinned search_path';
    END IF;

    -- 5. rights: natra_app yes; PUBLIC and natra_licensing no
    IF NOT has_function_privilege('natra_app', 'license_status(uuid)', 'EXECUTE') THEN RAISE EXCEPTION '5a natra_app cannot execute'; END IF;
    IF has_function_privilege('natra_licensing', 'license_status(uuid)', 'EXECUTE') THEN RAISE EXCEPTION '5b natra_licensing can execute'; END IF;
    IF EXISTS (SELECT 1 FROM pg_proc p, aclexplode(coalesce(p.proacl, acldefault('f', p.proowner))) a
               WHERE p.proname = 'license_status' AND a.grantee = 0 AND a.privilege_type = 'EXECUTE') THEN
        RAISE EXCEPTION '5c PUBLIC can execute';
    END IF;
END $$;

-- 6. re-running 010 (the repeatable grants file) must keep the grant and still revoke helpers
\i postgres/010_grants.sql

DO $$
BEGIN
    IF NOT has_function_privilege('natra_app', 'license_status(uuid)', 'EXECUTE') THEN RAISE EXCEPTION '6a 010 removed the grant'; END IF;
    IF has_function_privilege('natra_app', 'push_apply_users(uuid, uuid, jsonb)', 'EXECUTE') THEN RAISE EXCEPTION '6b helper became executable'; END IF;
END $$;

-- 7. as natra_app: the call works and sees a revocation; the table itself is out of reach
SET LOCAL ROLE natra_app;
DO $$
DECLARE r jsonb; s text; refused int := 0;
BEGIN
    r := license_status('b1000000-0000-4000-8000-000000000004');
    IF r->>'status' <> 'revoked' THEN RAISE EXCEPTION '7a: %', r; END IF;
    FOREACH s IN ARRAY ARRAY['SELECT * FROM licensing.licenses', 'UPDATE licensing.licenses SET revoked = false',
                             'SELECT * FROM licensing.licenses WHERE license_id IS NOT NULL'] LOOP
        BEGIN EXECUTE s; RAISE EXCEPTION 'natra_app was allowed: %', s;
        EXCEPTION WHEN insufficient_privilege THEN refused := refused + 1; END;
    END LOOP;
    IF refused <> 3 THEN RAISE EXCEPTION '7b only % of 3 refused', refused; END IF;
END $$;
RESET ROLE;

-- 8. a revocation by the website takes effect at once
SET LOCAL ROLE natra_licensing;
UPDATE licensing.licenses SET revoked = true, revoked_at = now(), revoke_reason = 'test' WHERE license_id = 'b1000000-0000-4000-8000-000000000001';
RESET ROLE;
DO $$
BEGIN
    IF license_status('b1000000-0000-4000-8000-000000000001')->>'status' <> 'revoked' THEN RAISE EXCEPTION '8: revoke not visible'; END IF;
    IF schema_version() < 25 THEN RAISE EXCEPTION 'schema_version() < 25'; END IF;
END $$;

DO $$ BEGIN RAISE NOTICE '025_license_status_test: all checks passed'; END $$;
ROLLBACK;
