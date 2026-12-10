-- 014_currency_scale.sql
-- Integer money (plan Phase 1): amounts will be stored as whole "minor units".
-- `currency_scale` is how many minor units make one major unit:
--   100 = two decimals (19.99 stored as 1999). Default and the only value used so far.
-- Allowed: 1 (no decimals), 10, 100, 1000. Fixed once money is converted (P1-55+);
-- changing it later would silently rescale every stored amount.
--
-- Depends on: 001_initial.sql (settings table). Does not touch business tables.

ALTER TABLE settings ADD COLUMN currency_scale INTEGER NOT NULL DEFAULT 100
    CHECK (currency_scale IN (1, 10, 100, 1000));
