-- NATRA cloud schema, step 25 (P2-25): license_status(license_id), the optional online revocation check.
-- Run as the owner after 024:  psql -v ON_ERROR_STOP=1 -f postgres/025_license_status.sql
-- Test (from the repo root, it re-runs 010): psql -v ON_ERROR_STOP=1 -f postgres/tests/025_license_status_test.sql
-- Safe to run again. Only adds one function; the 012-023 order warnings do not apply.
--
-- WHAT IT DOES
--   The desktop app (role natra_app, which cannot see schema `licensing`, 011) asks during sync whether ITS license id
--   is still good, so a revoked license stops working at the next sync (plan section 14). Offline devices never call it.
--   license_status(p_license_id uuid) RETURNS jsonb, SECURITY DEFINER with a pinned search_path, so natra_app gets the
--   answer without any right on the table.
--
-- ANSWER (nothing else is ever returned: no machine code, customer, key, issuer or reason)
--   {ok, license_id, found, status, revoked, revoked_at, expires_at, server_time}
--   status: 'revoked' (flag set; wins over everything), 'expired' (expires_at <= now), 'active', 'unknown' (no such id).
--   `revoked` is true/false for a known license and JSON null for an unknown id, so "unknown" can never be misread as
--   "not revoked". A NULL argument gives {ok:false, error:'invalid_license_id'}; a malformed uuid is refused by the
--   uuid type itself before the function runs.
--   POLICY FOR THE CLIENT (P4/P3): only status 'revoked' (and a known, expired one the app also sees locally) should
--   block; 'unknown' and network errors must NOT lock a restaurant out (offline-first). The app still verifies its signed
--   key locally; this answer is advisory and never replaces that check.
--   Enumeration: license ids are random uuids and only the id is looked up (no listing, no partial match), so the
--   function leaks nothing about other licenses.
--
-- RIGHTS
--   EXECUTE for natra_app only (revoked from PUBLIC). 010 (the repeatable grants file) now lists license_status next to
--   push_changes, pull_changes and schema_version, so re-running 010 keeps this grant.

CREATE OR REPLACE FUNCTION license_status(p_license_id uuid) RETURNS jsonb
LANGUAGE plpgsql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog, pg_temp
AS $$
DECLARE
    l        licensing.licenses%ROWTYPE;
    v_status text;
BEGIN
    IF p_license_id IS NULL THEN
        RETURN jsonb_build_object('ok', false, 'error', 'invalid_license_id');
    END IF;

    SELECT * INTO l FROM licensing.licenses WHERE license_id = p_license_id;
    IF NOT FOUND THEN
        RETURN jsonb_build_object('ok', true, 'license_id', p_license_id, 'found', false, 'status', 'unknown',
            'revoked', NULL, 'revoked_at', NULL, 'expires_at', NULL, 'server_time', now());
    END IF;

    v_status := CASE
        WHEN l.revoked                                        THEN 'revoked'
        WHEN l.expires_at IS NOT NULL AND l.expires_at <= now() THEN 'expired'
        ELSE 'active'
    END;

    RETURN jsonb_build_object('ok', true, 'license_id', l.license_id, 'found', true, 'status', v_status,
        'revoked', l.revoked, 'revoked_at', l.revoked_at, 'expires_at', l.expires_at, 'server_time', now());
END;
$$;

REVOKE ALL ON FUNCTION license_status(uuid) FROM PUBLIC;
REVOKE ALL ON FUNCTION license_status(uuid) FROM natra_licensing;
GRANT EXECUTE ON FUNCTION license_status(uuid) TO natra_app;

COMMENT ON FUNCTION license_status(uuid) IS 'Advisory online check: status/revoked/expiry of one license id; callable by natra_app only.';

INSERT INTO schema_version (version, name) VALUES (25, '025_license_status')
ON CONFLICT (version) DO NOTHING;
