-- NATRA cloud schema, step 24 (P2-24): the `licenses` table (website side of device licensing).
-- Run as the owner after 023:  psql -v ON_ERROR_STOP=1 -f postgres/024_licenses.sql
-- Test: psql -v ON_ERROR_STOP=1 -f postgres/tests/024_licenses_test.sql
-- Safe to run again. Touches nothing in `public` except the schema_version row, so the 012-023 order warnings do not apply.
--
-- WHAT IT IS
--   One row per issued activation key (docs/OFFLINE_SYNC_PLAN.md sections 14/15). The key itself is a signed blob
--   verified offline in the app; this table is the website's record of it and the source of the optional online
--   revocation/renewal check (P2-25). It lives in schema `licensing` (created in 011), written by the website role
--   `natra_licensing`. It has NO link to restaurant data: no foreign key into `public`, and `restaurant_id` is only an
--   informational copy (the roles cannot see each other's tables, 011).
--
-- COLUMNS
--   license_id    uuid PK   the license id inside the signed payload; supplied by the website (no default, so the
--                           id in the key and the id in the row can never differ by accident)
--   machine_code  text      the device the key is bound to; 8..128 characters, no leading/trailing space. The exact
--                           format is fixed in P4-06; the website validates it strictly, this CHECK is only a floor.
--   customer      text      customer / restaurant name printed in the key
--   restaurant_id uuid NULL informational, filled when known (for support); not a foreign key
--   kid           text      id of the signing key that signed it (rotation, plan section 14)
--   license_key   text NULL the signed key as issued (`base64url(payload).base64url(signature)`); untrusted data for
--                           anything that reads it back, the app always re-verifies
--   issued_at     timestamptz, expires_at NULL (perpetual key; decision D1 is still pending), CHECK expires > issued
--   revoked, revoked_at, revoke_reason   revoke = set the flag (takes effect at the device's next sync);
--                           revoked_at is required when revoked, and must be empty when not (CHECK)
--   issued_by     text NULL admin who approved it (audit); created_at, updated_at (trigger)
--   A renewal is a NEW row for the same machine_code (later expiry); the old row may stay or be revoked. There is no
--   unique key on machine_code on purpose: the transfer/duplicate policy is decided by the website admin (plan 15).
--
-- RIGHTS
--   natra_licensing: SELECT, INSERT, UPDATE (no DELETE, no TRUNCATE: a license record is never erased, it is revoked).
--   natra_app: nothing here (no USAGE on the schema, 011). P2-25 gives it a SECURITY DEFINER function in `public`
--   that returns only the status of one license id.

CREATE TABLE IF NOT EXISTS licensing.licenses (
    license_id     uuid        PRIMARY KEY,
    machine_code   text        NOT NULL CHECK (length(machine_code) BETWEEN 8 AND 128 AND machine_code = btrim(machine_code)),
    customer       text        NOT NULL CHECK (length(btrim(customer)) > 0),
    restaurant_id  uuid,
    kid            text        NOT NULL CHECK (length(btrim(kid)) > 0),
    license_key    text,
    issued_at      timestamptz NOT NULL,
    expires_at     timestamptz,
    revoked        boolean     NOT NULL DEFAULT false,
    revoked_at     timestamptz,
    revoke_reason  text,
    issued_by      text,
    created_at     timestamptz NOT NULL DEFAULT now(),
    updated_at     timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT licenses_expiry_after_issue CHECK (expires_at IS NULL OR expires_at > issued_at),
    CONSTRAINT licenses_revoked_pairing CHECK ((revoked AND revoked_at IS NOT NULL) OR (NOT revoked AND revoked_at IS NULL))
);

CREATE INDEX IF NOT EXISTS ix_licenses_machine_code ON licensing.licenses (machine_code);
CREATE INDEX IF NOT EXISTS ix_licenses_customer     ON licensing.licenses (customer);

-- updated_at follows every UPDATE (the website cannot forget it).
CREATE OR REPLACE FUNCTION licensing.licenses_touch() RETURNS trigger
LANGUAGE plpgsql
SET search_path = pg_catalog, pg_temp
AS $$
BEGIN
    NEW.updated_at := clock_timestamp();   -- not now(): inside one transaction now() never moves
    RETURN NEW;
END;
$$;
REVOKE ALL ON FUNCTION licensing.licenses_touch() FROM PUBLIC;

DROP TRIGGER IF EXISTS trg_licenses_touch ON licensing.licenses;
CREATE TRIGGER trg_licenses_touch
    BEFORE UPDATE ON licensing.licenses
    FOR EACH ROW EXECUTE FUNCTION licensing.licenses_touch();

-- Rights, written next to the table (011: nothing is granted by default).
REVOKE ALL ON licensing.licenses FROM PUBLIC;
REVOKE ALL ON licensing.licenses FROM natra_app;
REVOKE ALL ON licensing.licenses FROM natra_licensing;
GRANT SELECT, INSERT, UPDATE ON licensing.licenses TO natra_licensing;

COMMENT ON TABLE licensing.licenses IS 'One row per issued activation key; revoke by flag, never delete; written by natra_licensing only.';

INSERT INTO schema_version (version, name) VALUES (24, '024_licenses')
ON CONFLICT (version) DO NOTHING;
