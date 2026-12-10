-- NATRA cloud schema, step 3 (P2-03): raw materials, purchases, month
-- closings (header, lines, audit) and expenses. Follows the conventions in the
-- header of 001_schema.sql and the payload tables in docs/SYNC_PAYLOADS.md.
--
-- Run: psql -v ON_ERROR_STOP=1 -f postgres/003_materials_expenses.sql  (after 001, 002)
-- Safe to run again: every statement is IF NOT EXISTS.
-- Indexes on (restaurant_id, updated_at) and on foreign-key columns: P2-05.
-- Closed-month rules (purchases/expenses into a closed month) are P2-18+.
--
-- DECISION (changes the Time line of 001): purchase_date and expense_date are
-- timestamptz, NOT date. The app stores 'YYYY-MM-DD HH:MM:SS' and the local
-- closed-month guards decide the month with date(x, '+3 hours') (Ethiopia
-- time), so the time of day matters; a plain date would move rows across the
-- month boundary. Only period_month (always the 1st of a month) is a date.
--
-- Columns mirror the payload exactly. closing lines and audit rows have no
-- created_at in the payload (lines: updated_at only; audit: recorded_at).

-- Raw materials. Name unique per restaurant among live rows only (like the
-- local uq_raw_materials_name index).
CREATE TABLE IF NOT EXISTS raw_materials (
    id             uuid        PRIMARY KEY,
    restaurant_id  uuid        NOT NULL REFERENCES restaurants(id),
    device_id      uuid,
    name           text        NOT NULL,
    unit           text        NOT NULL DEFAULT 'unit',
    is_active      boolean     NOT NULL DEFAULT true,
    created_at     timestamptz NOT NULL DEFAULT now(),
    updated_at     timestamptz NOT NULL DEFAULT now(),
    deleted_at     timestamptz
);

CREATE UNIQUE INDEX IF NOT EXISTS uq_raw_materials_name
    ON raw_materials (restaurant_id, name) WHERE deleted_at IS NULL;

-- Purchases. total_cost is stored (never recomputed as quantity * unit_cost:
-- a unit cost can be rounded). quantity is a stock amount, not money.
CREATE TABLE IF NOT EXISTS raw_material_purchases (
    id              uuid             PRIMARY KEY,
    restaurant_id   uuid             NOT NULL REFERENCES restaurants(id),
    device_id       uuid,
    raw_material_id uuid             NOT NULL REFERENCES raw_materials(id) ON DELETE RESTRICT,
    quantity        double precision NOT NULL CHECK (quantity > 0),
    unit_cost       bigint           NOT NULL CHECK (unit_cost >= 0),
    total_cost      bigint           NOT NULL,
    supplier        text,
    purchase_date   timestamptz      NOT NULL DEFAULT now(),
    note            text,
    created_at      timestamptz      NOT NULL DEFAULT now(),
    updated_at      timestamptz      NOT NULL DEFAULT now(),
    deleted_at      timestamptz
);

-- Month closings. One per restaurant and month, like the local UNIQUE
-- (period_month); the unique index covers soft-deleted rows too (a deleted
-- closing still blocks its month, same as locally; revisit with pull, P1-72).
CREATE TABLE IF NOT EXISTS raw_material_month_closings (
    id             uuid        PRIMARY KEY,
    restaurant_id  uuid        NOT NULL REFERENCES restaurants(id),
    device_id      uuid,
    period_month   date        NOT NULL CHECK (extract(day FROM period_month) = 1),
    status         text        NOT NULL DEFAULT 'draft' CHECK (status IN ('draft', 'closed')),
    created_at     timestamptz NOT NULL DEFAULT now(),
    updated_at     timestamptz NOT NULL DEFAULT now(),
    closed_at      timestamptz,
    deleted_at     timestamptz,
    CHECK (
        (status = 'draft'  AND closed_at IS NULL)
        OR
        (status = 'closed' AND closed_at IS NOT NULL)
    )
);

CREATE UNIQUE INDEX IF NOT EXISTS uq_rm_closings_month
    ON raw_material_month_closings (restaurant_id, period_month);

-- Closing lines. Quantities are stock amounts (double precision), *_value are
-- money (bigint minor units). remaining_quantity and closing_value are both
-- NULL (uncounted) or both set. Soft-deleted lines keep their slot in the
-- unique index (saving the draft again revives them, P1-71).
CREATE TABLE IF NOT EXISTS raw_material_month_closing_lines (
    id                 uuid             PRIMARY KEY,
    restaurant_id      uuid             NOT NULL REFERENCES restaurants(id),
    device_id          uuid,
    closing_id         uuid             NOT NULL REFERENCES raw_material_month_closings(id) ON DELETE CASCADE,
    raw_material_id    uuid             NOT NULL REFERENCES raw_materials(id) ON DELETE RESTRICT,
    opening_quantity   double precision NOT NULL DEFAULT 0 CHECK (opening_quantity >= 0),
    opening_value      bigint           NOT NULL DEFAULT 0 CHECK (opening_value >= 0),
    purchased_quantity double precision NOT NULL DEFAULT 0 CHECK (purchased_quantity >= 0),
    purchased_value    bigint           NOT NULL DEFAULT 0 CHECK (purchased_value >= 0),
    remaining_quantity double precision CHECK (remaining_quantity IS NULL OR remaining_quantity >= 0),
    closing_value      bigint           CHECK (closing_value IS NULL OR closing_value >= 0),
    updated_at         timestamptz      NOT NULL DEFAULT now(),
    deleted_at         timestamptz,
    UNIQUE (closing_id, raw_material_id),
    CHECK (remaining_quantity IS NULL
           OR remaining_quantity <= opening_quantity + purchased_quantity + 0.000001),
    CHECK (
        (remaining_quantity IS NULL AND closing_value IS NULL)
        OR
        (remaining_quantity IS NOT NULL AND closing_value IS NOT NULL)
    )
);

-- Audit of reopened months. Append-only record (soft delete column kept for
-- payload parity); recorded_at is when the reopening happened.
CREATE TABLE IF NOT EXISTS raw_material_closing_audit (
    id             uuid        PRIMARY KEY,
    restaurant_id  uuid        NOT NULL REFERENCES restaurants(id),
    device_id      uuid,
    closing_id     uuid        NOT NULL REFERENCES raw_material_month_closings(id) ON DELETE RESTRICT,
    action         text        NOT NULL CHECK (action IN ('reopen')),
    reason         text        NOT NULL CHECK (length(trim(reason)) >= 5),
    recorded_at    timestamptz NOT NULL DEFAULT now(),
    updated_at     timestamptz NOT NULL DEFAULT now(),
    deleted_at     timestamptz
);

-- Expenses. amount is always above 0 (minor units).
CREATE TABLE IF NOT EXISTS expenses (
    id             uuid        PRIMARY KEY,
    restaurant_id  uuid        NOT NULL REFERENCES restaurants(id),
    device_id      uuid,
    category       text        NOT NULL,
    description    text,
    amount         bigint      NOT NULL CHECK (amount > 0),
    expense_date   timestamptz NOT NULL DEFAULT now(),
    note           text,
    created_at     timestamptz NOT NULL DEFAULT now(),
    updated_at     timestamptz NOT NULL DEFAULT now(),
    deleted_at     timestamptz
);

COMMENT ON TABLE  raw_materials IS 'Raw material catalog; name unique per restaurant among live rows.';
COMMENT ON TABLE  raw_material_purchases IS 'Cost events; use total_cost, never quantity * unit_cost.';
COMMENT ON COLUMN raw_material_purchases.purchase_date IS 'Instant (UTC); the month is decided in Ethiopia time (+03) by the closed-month rule.';
COMMENT ON TABLE  raw_material_month_closings IS 'Month-end stock valuation header; period_month is the 1st of the month.';
COMMENT ON TABLE  raw_material_month_closing_lines IS 'Per-material opening/purchased/closing quantities and values.';
COMMENT ON TABLE  raw_material_closing_audit IS 'Append-only record of reopened months.';
COMMENT ON TABLE  expenses IS 'Other operating expenses; amount is integer minor units > 0.';
COMMENT ON COLUMN expenses.expense_date IS 'Instant (UTC); the month is decided in Ethiopia time (+03).';
