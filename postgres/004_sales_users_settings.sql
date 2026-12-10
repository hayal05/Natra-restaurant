-- NATRA cloud schema, step 4 (P2-04): users, sales, sale_items and the
-- non-secret settings. Follows the conventions in the header of 001_schema.sql
-- and the payload tables in docs/SYNC_PAYLOADS.md.
--
-- Run: psql -v ON_ERROR_STOP=1 -f postgres/004_sales_users_settings.sql  (after 001-003)
-- Safe to run again: every statement is IF NOT EXISTS.
-- Indexes: P2-05. Closed-month and settlement rules: P2-18+.
--
-- Never stored here (see "Never sent" in SYNC_PAYLOADS.md): lockout counters
-- of users, sync switch / Turso credentials / device_id / backup_enabled of
-- settings. users.password_hash is the bcrypt hash, never a password.

-- Users. Username is unique per restaurant among live rows (local: unique
-- among live rows on the one machine).
CREATE TABLE IF NOT EXISTS users (
    id             uuid        PRIMARY KEY,
    restaurant_id  uuid        NOT NULL REFERENCES restaurants(id),
    device_id      uuid,
    username       text        NOT NULL,
    password_hash  text        NOT NULL,
    full_name      text        NOT NULL,
    role           text        NOT NULL DEFAULT 'admin' CHECK (role IN ('admin', 'staff')),
    is_active      boolean     NOT NULL DEFAULT true,
    created_at     timestamptz NOT NULL DEFAULT now(),
    updated_at     timestamptz NOT NULL DEFAULT now(),
    deleted_at     timestamptz
);

CREATE UNIQUE INDEX IF NOT EXISTS uq_users_username
    ON users (restaurant_id, username) WHERE deleted_at IS NULL;

-- Sales (one row per receipt). Totals are bigint minor units, stored at
-- checkout and never recomputed. A reversal sets is_reversed/reversed_at, a
-- settlement sets is_settled/settled_at; the row is never removed.
CREATE TABLE IF NOT EXISTS sales (
    id              uuid        PRIMARY KEY,
    restaurant_id   uuid        NOT NULL REFERENCES restaurants(id),
    device_id       uuid,
    waiter_id       uuid        NOT NULL REFERENCES waiters(id) ON DELETE RESTRICT,
    user_id         uuid        REFERENCES users(id) ON DELETE SET NULL,
    total_quantity  integer     NOT NULL DEFAULT 0,
    total_amount    bigint      NOT NULL DEFAULT 0,
    total_cost      bigint      NOT NULL DEFAULT 0,
    total_profit    bigint      NOT NULL DEFAULT 0,
    payment_method  text        NOT NULL DEFAULT 'cash' CHECK (payment_method IN ('cash', 'card', 'other')),
    is_settled      boolean     NOT NULL DEFAULT false,
    settled_at      timestamptz,
    note            text,
    is_reversed     boolean     NOT NULL DEFAULT false,
    reversed_at     timestamptz,
    created_at      timestamptz NOT NULL DEFAULT now(),
    updated_at      timestamptz NOT NULL DEFAULT now(),
    deleted_at      timestamptz
);

-- Sale lines. item_name / item_type / unit_price / unit_cost are snapshots at
-- the time of sale; unit_cost is NULL for cookable items. Written together
-- with the sale, never edited afterwards.
CREATE TABLE IF NOT EXISTS sale_items (
    id             uuid        PRIMARY KEY,
    restaurant_id  uuid        NOT NULL REFERENCES restaurants(id),
    device_id      uuid,
    sale_id        uuid        NOT NULL REFERENCES sales(id) ON DELETE CASCADE,
    item_id        uuid        NOT NULL REFERENCES items(id) ON DELETE RESTRICT,
    item_name      text        NOT NULL,
    item_type      text        NOT NULL CHECK (item_type IN ('ready_made', 'cookable')),
    quantity       integer     NOT NULL CHECK (quantity > 0),
    unit_price     bigint      NOT NULL,
    unit_cost      bigint,
    line_total     bigint      NOT NULL,
    line_cost      bigint      NOT NULL DEFAULT 0,
    created_at     timestamptz NOT NULL DEFAULT now(),
    updated_at     timestamptz NOT NULL DEFAULT now(),
    deleted_at     timestamptz
);

-- Settings: restaurant-wide values only, one row per restaurant. Keyed by
-- restaurant_id (local settings.id is always 1 and is not stored). No
-- device_id / deleted_at: the payload has none. currency_scale is the divisor
-- of every money column of this restaurant and must not change after the
-- money migration.
CREATE TABLE IF NOT EXISTS settings (
    restaurant_id    uuid        PRIMARY KEY REFERENCES restaurants(id),
    restaurant_name  text        NOT NULL DEFAULT 'My Restaurant',
    currency         text        NOT NULL DEFAULT 'USD',
    currency_scale   integer     NOT NULL DEFAULT 100 CHECK (currency_scale IN (1, 10, 100, 1000)),
    is_initialized   boolean     NOT NULL DEFAULT false,
    created_at       timestamptz NOT NULL DEFAULT now(),
    updated_at       timestamptz NOT NULL DEFAULT now()
);

COMMENT ON TABLE  users IS 'Login accounts; password_hash is a bcrypt hash; lockout state stays local.';
COMMENT ON TABLE  sales IS 'Receipts; money columns are integer minor units (settings.currency_scale).';
COMMENT ON COLUMN sales.user_id IS 'Cashier; NULL when unknown or the user row is gone.';
COMMENT ON TABLE  sale_items IS 'Receipt lines with snapshots of name, type, price and cost.';
COMMENT ON TABLE  settings IS 'Non-secret restaurant settings, keyed by restaurant_id (local id 1 is not stored).';
