-- NATRA cloud schema, step 6 (P2-06): the change log. Every change applied by
-- push_changes (P2-12..P2-15) is appended here with a new `seq`; devices pull
-- by cursor: "give me everything for my restaurant after seq N" (P2-16).
--
-- Run: psql -v ON_ERROR_STOP=1 -f postgres/006_change_log.sql  (after 001-005)
-- Safe to run again: every statement is IF NOT EXISTS.
-- Test: psql -v ON_ERROR_STOP=1 -f postgres/tests/006_change_log_test.sql
--       (runs inside a transaction that is rolled back; leaves nothing).
--
-- Columns follow the outbox envelope in docs/SYNC_PAYLOADS.md:
--   record_id  text, not uuid: it is the envelope's record_id as the app sent
--              it (a UUID string for every table the cloud stores).
--   op         insert | update | delete ("delete" always means "mark deleted",
--              never a physical delete).
--   payload    the full row snapshot as jsonb (an object, never null/array).
-- The log is append-only by convention: no function updates or deletes rows;
-- the app role gets no table rights at all (P2-09/P2-10). Purging old entries
-- is a retention task (P5-09), done by an owner-only routine.
--
-- CURSOR WARNING for P2-15/P2-16: a bigserial is not transaction-ordered.
-- Two pushes running at once can commit seq 11 before seq 10, so a device that
-- already read 11 would never see 10. push_changes must therefore serialise
-- per restaurant (e.g. pg_advisory_xact_lock on the restaurant id) before it
-- inserts, so that seq order = commit order within one restaurant. Do not
-- rely on gaps being absent: sequences also skip numbers on rollback.

CREATE TABLE IF NOT EXISTS change_log (
    seq            bigserial   PRIMARY KEY,
    restaurant_id  uuid        NOT NULL REFERENCES restaurants(id),
    table_name     text        NOT NULL CHECK (table_name IN (
                       'settings', 'users', 'waiters', 'categories', 'items',
                       'raw_materials', 'raw_material_purchases',
                       'raw_material_month_closings',
                       'raw_material_month_closing_lines',
                       'raw_material_closing_audit', 'expenses',
                       'sales', 'sale_items')),
    record_id      text        NOT NULL CHECK (length(record_id) > 0),
    op             text        NOT NULL CHECK (op IN ('insert', 'update', 'delete')),
    payload        jsonb       NOT NULL CHECK (jsonb_typeof(payload) = 'object'),
    device_id      uuid,
    created_at     timestamptz NOT NULL DEFAULT now()
);

-- The pull query: one restaurant, after a cursor, in order.
CREATE INDEX IF NOT EXISTS ix_change_log_rest_seq
    ON change_log (restaurant_id, seq);

COMMENT ON TABLE  change_log IS 'Append-only feed of applied changes; devices pull by (restaurant_id, seq).';
COMMENT ON COLUMN change_log.seq IS 'Cursor. Not gap-free and not commit-ordered unless push_changes serialises per restaurant.';
COMMENT ON COLUMN change_log.device_id IS 'Device that pushed the change; lets pull skip a device''s own changes.';
