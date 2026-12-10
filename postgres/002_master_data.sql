-- NATRA cloud schema, step 2 (P2-02): master data tables waiters, categories,
-- items. Follows the conventions in the header of 001_schema.sql and the
-- payload tables in docs/SYNC_PAYLOADS.md.
--
-- Run: psql -v ON_ERROR_STOP=1 -f postgres/002_master_data.sql   (after 001)
-- Safe to run again: every statement is IF NOT EXISTS.
-- Indexes on (restaurant_id, updated_at) and on foreign-key columns come in
-- P2-05; only the two unique indexes that are business rules are here.
-- Tenant note: restaurant_id is NOT NULL here (local rows may still be NULL
-- until the first sync stamps them; the push function fills it, P2-12/P2-17).
-- Cross-tenant references (an item pointing at another restaurant's category)
-- are prevented by the functions, which filter by restaurant_id in P2-17.

-- Waiters. Local: is_active 0/1 -> boolean; deactivated with is_active,
-- soft-deleted with deleted_at.
CREATE TABLE IF NOT EXISTS waiters (
    id             uuid        PRIMARY KEY,
    restaurant_id  uuid        NOT NULL REFERENCES restaurants(id),
    device_id      uuid,
    full_name      text        NOT NULL,
    phone          text,
    profile_photo  text,
    is_active      boolean     NOT NULL DEFAULT true,
    created_at     timestamptz NOT NULL DEFAULT now(),
    updated_at     timestamptz NOT NULL DEFAULT now(),
    deleted_at     timestamptz
);

COMMENT ON TABLE  waiters IS 'Waiters; mirrors local waiters (without legacy_id).';
COMMENT ON COLUMN waiters.profile_photo IS 'Stored as sent by the app (text); never interpreted by the database.';

-- Categories. Name is unique per restaurant among live rows only (a deleted
-- name can be reused), like the local uq_categories_name index.
CREATE TABLE IF NOT EXISTS categories (
    id             uuid        PRIMARY KEY,
    restaurant_id  uuid        NOT NULL REFERENCES restaurants(id),
    device_id      uuid,
    name           text        NOT NULL,
    description    text,
    created_at     timestamptz NOT NULL DEFAULT now(),
    updated_at     timestamptz NOT NULL DEFAULT now(),
    deleted_at     timestamptz
);

CREATE UNIQUE INDEX IF NOT EXISTS uq_categories_name
    ON categories (restaurant_id, name) WHERE deleted_at IS NULL;

COMMENT ON TABLE categories IS 'Item categories; name unique per restaurant among live rows.';

-- Items. type ready_made needs purchase_cost; cookable has purchase_cost NULL
-- (same CHECK as the local table). Money is bigint minor units.
CREATE TABLE IF NOT EXISTS items (
    id             uuid        PRIMARY KEY,
    restaurant_id  uuid        NOT NULL REFERENCES restaurants(id),
    device_id      uuid,
    category_id    uuid        REFERENCES categories(id) ON DELETE SET NULL,
    name           text        NOT NULL,
    type           text        NOT NULL CHECK (type IN ('ready_made', 'cookable')),
    purchase_cost  bigint      CHECK (purchase_cost IS NULL OR purchase_cost >= 0),
    selling_price  bigint      NOT NULL CHECK (selling_price >= 0),
    is_active      boolean     NOT NULL DEFAULT true,
    created_at     timestamptz NOT NULL DEFAULT now(),
    updated_at     timestamptz NOT NULL DEFAULT now(),
    deleted_at     timestamptz,
    CHECK (
        (type = 'ready_made' AND purchase_cost IS NOT NULL)
        OR
        (type = 'cookable' AND purchase_cost IS NULL)
    )
);

COMMENT ON TABLE  items IS 'Menu items; money columns are integer minor units (restaurant currency_scale).';
COMMENT ON COLUMN items.purchase_cost IS 'Minor units; required for ready_made, NULL for cookable.';
