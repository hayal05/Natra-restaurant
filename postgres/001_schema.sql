-- NATRA cloud schema, step 1 (P2-01): the restaurants table and the conventions
-- every later table follows. Plain PostgreSQL (13+), no extensions, no
-- session settings (the pooled endpoint does not keep them).
--
-- Run: psql -v ON_ERROR_STOP=1 -f postgres/001_schema.sql
-- Safe to run again: every statement is IF NOT EXISTS / OR REPLACE.
-- Files run in order: 001_schema.sql, then the later numbered files.
--
-- ---------------------------------------------------------------------------
-- CONVENTIONS (the contract with docs/SYNC_PAYLOADS.md; P2-02..P2-08 follow it)
-- ---------------------------------------------------------------------------
-- Names     Same table and column names as the local SQLite schema. Local-only
--           columns (legacy_id, lockout counters, sync switches, device id of
--           settings, backup_enabled) do not exist here.
-- Ids       uuid primary key. Local ids are UUIDv7 text; the app sends them as
--           text and the functions cast them. No serial ids for business rows.
--           The one exception is local `settings.id` (always 1): in the cloud
--           `settings` is keyed by restaurant_id instead.
-- Tenant    Every business row has `restaurant_id uuid NOT NULL REFERENCES
--           restaurants(id)`. Every function filters by it (P2-17).
-- Writers   `device_id uuid` = the device that wrote the row (nullable: old rows).
-- Money     bigint, integer minor units (divisor: the restaurant's
--           currency_scale, 1/10/100/1000). Never numeric/real/float.
-- Quantity  Stock quantities stay double precision (they are not money).
-- Time      timestamptz, always UTC. The app sends SQLite text
--           'YYYY-MM-DD HH:MM:SS' (UTC); the functions cast it with
--           `(text || '+00')::timestamptz`. purchase_date and expense_date
--           are timestamptz too (the closed-month rule needs the time of day:
--           month = date(x, '+3 hours'), Ethiopia time; see 003). Only
--           period_month (always the 1st) is a `date`.
-- Rows      created_at / updated_at timestamptz NOT NULL DEFAULT now();
--           deleted_at timestamptz NULL. Soft delete only: rows are never
--           physically deleted (blocked by a rule in P2-22).
-- Flags     boolean in Postgres; the payload's 0/1 is converted by the functions.
-- Conflicts Last write wins on updated_at; ties favour the higher change_log
--           seq (P2-13).
-- Version   From 007 on, each numbered file ends by recording itself in
--           schema_version (version = file number); schema_version() reads it.
-- Licensing Website/licensing tables live in schema `licensing` (P2-11, P2-20+),
--           owned by role natra_licensing's rules; restaurant tables stay in public.
-- Access    The app role gets EXECUTE on the sync functions only, never table
--           rights (P2-09, P2-10).
-- ---------------------------------------------------------------------------

-- One row per restaurant. Created by the first device that syncs; the id is the
-- same value as the local `settings.restaurant_id`.
CREATE TABLE IF NOT EXISTS restaurants (
    id              uuid        PRIMARY KEY,
    created_at      timestamptz NOT NULL DEFAULT now(),
    -- Device that first registered this restaurant (informational).
    first_device_id uuid
);

COMMENT ON TABLE  restaurants IS 'One row per restaurant; id = local settings.restaurant_id.';
COMMENT ON COLUMN restaurants.first_device_id IS 'Device that first synced this restaurant; informational only.';
