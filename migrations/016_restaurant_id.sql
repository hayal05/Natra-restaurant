-- 016_restaurant_id.sql
-- One id per restaurant (UUIDv7), shared by all of its devices.
-- Generated once, when the first administrator is created (first-run setup);
-- an installation that is already set up gets one at its next start.
-- A device that later *joins* an existing restaurant receives that
-- restaurant's id from the cloud instead of generating its own (sync phase).
--
-- Nullable: the value is generated in Rust (SQLite cannot create a UUID in a
-- column default). Stays NULL on a fresh, not-yet-initialized database.
--
-- Depends on: 001_initial.sql (settings table).

ALTER TABLE settings ADD COLUMN restaurant_id TEXT;
