-- NATRA cloud schema, step 5 (P2-05): indexes.
--
-- Run: psql -v ON_ERROR_STOP=1 -f postgres/005_indexes.sql  (after 001-004)
-- Safe to run again: every statement is IF NOT EXISTS.
--
-- 1. (restaurant_id, updated_at) on every synced table: pull_changes and
--    last-write-wins read "this restaurant, changed since X". It also serves
--    the restaurant_id foreign key (leading column).
-- 2. One index per foreign-key column that is not already the leading column
--    of a unique index or primary key (Postgres does not index FKs itself;
--    without them parent deletes/restrict checks and joins scan the table).
--    Already covered, so not repeated: raw_material_month_closing_lines.closing_id
--    (leading column of UNIQUE (closing_id, raw_material_id)).
-- Not indexed on purpose: `settings` (one row, primary key restaurant_id).
-- Report date ranges (sales.created_at, purchases, expenses) are added when
-- the reporting functions exist, not guessed now.
-- 1. Change-feed indexes
CREATE INDEX IF NOT EXISTS ix_waiters_rest_upd
    ON waiters (restaurant_id, updated_at);
CREATE INDEX IF NOT EXISTS ix_categories_rest_upd
    ON categories (restaurant_id, updated_at);
CREATE INDEX IF NOT EXISTS ix_items_rest_upd
    ON items (restaurant_id, updated_at);
CREATE INDEX IF NOT EXISTS ix_raw_materials_rest_upd
    ON raw_materials (restaurant_id, updated_at);
CREATE INDEX IF NOT EXISTS ix_raw_material_purchases_rest_upd
    ON raw_material_purchases (restaurant_id, updated_at);
CREATE INDEX IF NOT EXISTS ix_raw_material_month_closings_rest_upd
    ON raw_material_month_closings (restaurant_id, updated_at);
CREATE INDEX IF NOT EXISTS ix_raw_material_month_closing_lines_rest_upd
    ON raw_material_month_closing_lines (restaurant_id, updated_at);
CREATE INDEX IF NOT EXISTS ix_raw_material_closing_audit_rest_upd
    ON raw_material_closing_audit (restaurant_id, updated_at);
CREATE INDEX IF NOT EXISTS ix_expenses_rest_upd
    ON expenses (restaurant_id, updated_at);
CREATE INDEX IF NOT EXISTS ix_users_rest_upd
    ON users (restaurant_id, updated_at);
CREATE INDEX IF NOT EXISTS ix_sales_rest_upd
    ON sales (restaurant_id, updated_at);
CREATE INDEX IF NOT EXISTS ix_sale_items_rest_upd
    ON sale_items (restaurant_id, updated_at);

-- 2. Foreign-key indexes
CREATE INDEX IF NOT EXISTS ix_items_category_id
    ON items (category_id);
CREATE INDEX IF NOT EXISTS ix_raw_material_purchases_raw_material_id
    ON raw_material_purchases (raw_material_id);
CREATE INDEX IF NOT EXISTS ix_raw_material_month_closing_lines_raw_material_id
    ON raw_material_month_closing_lines (raw_material_id);
CREATE INDEX IF NOT EXISTS ix_raw_material_closing_audit_closing_id
    ON raw_material_closing_audit (closing_id);
CREATE INDEX IF NOT EXISTS ix_sales_waiter_id
    ON sales (waiter_id);
CREATE INDEX IF NOT EXISTS ix_sales_user_id
    ON sales (user_id);
CREATE INDEX IF NOT EXISTS ix_sale_items_sale_id
    ON sale_items (sale_id);
CREATE INDEX IF NOT EXISTS ix_sale_items_item_id
    ON sale_items (item_id);
