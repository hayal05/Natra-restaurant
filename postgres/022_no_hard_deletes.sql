-- NATRA cloud schema, step 22 (P2-22): no hard deletes; soft delete only.
-- Run as the owner after 021:  psql -v ON_ERROR_STOP=1 -f postgres/022_no_hard_deletes.sql
-- Test: psql -v ON_ERROR_STOP=1 -f postgres/tests/022_no_hard_deletes_test.sql
-- Safe to run again. It only adds triggers and a function, so it does not interact with the 012-021 order warnings.
--
-- THE RULE
--   The 13 synced data tables never lose a row. A removal is an UPDATE that sets deleted_at (that is what a
--   `delete` entry of push_changes does since 013). Every one of these tables gets
--     * a BEFORE DELETE row trigger  -> DELETE raises error 23000 (integrity_constraint_violation), whoever runs it,
--       the owner included (natra_app already has no DELETE privilege, 009/010; this closes the owner / mistakes);
--     * a BEFORE TRUNCATE statement trigger -> same error (TRUNCATE skips row triggers, so it needs its own).
--   Covered: waiters, categories, items, raw_materials, raw_material_purchases, raw_material_month_closings,
--   raw_material_month_closing_lines, raw_material_closing_audit, expenses, users, sales, sale_items, settings.
--   Not covered on purpose: restaurants, devices (a device may have to be retired), change_log (retention,
--   P5-09/P5-10), schema_version.
--   Consequence: the two ON DELETE CASCADE clauses (closing lines, sale items) can never fire.
--   Maintenance: a deliberate purge (e.g. GDPR erase, test clean-up) must be done by the owner on purpose:
--     ALTER TABLE <t> DISABLE TRIGGER trg_no_hard_delete;  ...  ENABLE TRIGGER again.  Never from the app.

CREATE OR REPLACE FUNCTION forbid_hard_delete() RETURNS trigger
LANGUAGE plpgsql
SET search_path = public, pg_temp
AS $$
BEGIN
    RAISE EXCEPTION 'hard delete of % is not allowed: set deleted_at instead', TG_TABLE_NAME
        USING ERRCODE = '23000';
END;
$$;
REVOKE ALL ON FUNCTION forbid_hard_delete() FROM PUBLIC;

DO $$
DECLARE t text;
BEGIN
    FOREACH t IN ARRAY ARRAY['waiters', 'categories', 'items', 'raw_materials', 'raw_material_purchases',
        'raw_material_month_closings', 'raw_material_month_closing_lines', 'raw_material_closing_audit',
        'expenses', 'users', 'sales', 'sale_items', 'settings'] LOOP
        EXECUTE format('DROP TRIGGER IF EXISTS trg_no_hard_delete ON %I', t);
        EXECUTE format('CREATE TRIGGER trg_no_hard_delete BEFORE DELETE ON %I FOR EACH ROW EXECUTE FUNCTION forbid_hard_delete()', t);
        EXECUTE format('DROP TRIGGER IF EXISTS trg_no_truncate ON %I', t);
        EXECUTE format('CREATE TRIGGER trg_no_truncate BEFORE TRUNCATE ON %I FOR EACH STATEMENT EXECUTE FUNCTION forbid_hard_delete()', t);
    END LOOP;
END $$;

INSERT INTO schema_version (version, name) VALUES (22, '022_no_hard_deletes')
ON CONFLICT (version) DO NOTHING;
