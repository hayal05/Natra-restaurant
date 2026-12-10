# Sync payload contract (P1-82)

What the outbox (`sync_queue`) carries for each syncable table, and what it must never carry. Code: `src-tauri/src/sync/record.rs` (`record_change`, `SYNCABLE_TABLES`, `is_local_only`). Column lists below are taken from the final schema after migrations 001-033 (`uuid_migrations.rs`, `money_migrations.rs`, `032_updated_at.sql`) and checked against the tests in `record.rs`.

## Envelope

One `sync_queue` row per change (`033_sync_queue_uuid.sql`):

| Column | Meaning |
|---|---|
| `id` | Push order (integer, ascending). Pushing must follow it. |
| `table_name` | One of the 13 tables below. |
| `record_id` | Row id: a UUID string, except `settings` which is `"1"`. |
| `operation` | `insert`, `update` or `delete`. |
| `payload` | JSON object, the full row as it was right after the write (see below). |
| `status`, `attempts`, `last_error`, `created_at`, `synced_at` | Local bookkeeping, never sent. |

## Payload rules (all tables)

1. **Full snapshot, not a diff.** Every payload holds all non-local columns of the row. A receiver replaces the whole row; there is no field merge (see `sync/conflict.rs`).
2. **Keys are the column names.** A column with no value is JSON `null`; keys are never omitted for that.
3. **Types.** Text columns are JSON strings, integers are JSON numbers, `REAL` columns are JSON numbers. Booleans (`is_active`, `is_settled`, `is_reversed`, `is_initialized`) are `0` or `1`, not `true`/`false`. Blobs are refused.
4. **Dates and times** are text in SQLite format `YYYY-MM-DD HH:MM:SS` (UTC), except `period_month` (`YYYY-MM-01`) and `purchase_date`/`expense_date`, which keep whatever the writer stored (same format by default). Plain string comparison orders them.
5. **Money is integer minor units** (`INTEGER`), never decimals. The divisor is `settings.currency_scale` (1, 10, 100 or 1000), which travels in the `settings` payload. Columns: `items`: `purchase_cost`, `selling_price`; `sales`: `total_amount`, `total_cost`, `total_profit`; `sale_items`: `unit_price`, `unit_cost`, `line_total`, `line_cost`; `raw_material_purchases`: `unit_cost`, `total_cost`; `expenses`: `amount`; `raw_material_month_closing_lines`: `opening_value`, `purchased_value`, `closing_value`.
6. **Ids are UUIDv7 strings.** Foreign keys hold the parent's UUID. `legacy_id` (old integer ids from before the UUID migration) is local and never sent.
7. **Soft deletes keep the row.** A deleted row stays in the table with `deleted_at` set and is sent as a normal snapshot. Services use `update` for this. The one place that writes `delete` is month closing: a closing line retired because its material was soft-deleted, if that line was already queued before. Its payload is still the full snapshot with `deleted_at` set. A receiver must treat `delete` as "mark deleted", never as a physical delete. Saving the draft again can revive such a line (`deleted_at` back to `null`), sent as `insert` or `update`.
8. **Conflicts:** last write wins on `updated_at` (ties favour the remote copy). Every table below has `updated_at`; `sale_items`, `raw_material_month_closing_lines` and `raw_material_closing_audit` got theirs from migration 032 (audit also keeps `recorded_at`).
9. **Stamps.** `restaurant_id` and `device_id` identify the restaurant and the device that wrote the row. They can be `null` on rows created before those columns existed.

## Never sent

| Table | Left out | Why |
|---|---|---|
| all | `legacy_id` | Local bridge to old integer ids. |
| `users` | `failed_login_attempts`, `locked_until` | Lockout state of this machine's login screen. |
| `settings` | `sync_enabled`, `device_id`, `backup_enabled` (and the connection fields added in P3-05) | Per-device switches and identity, never leave the device. The old `turso_url` and `turso_auth_token` columns were dropped by migration 034. |
| `settings` | `device_id` | A pulled row would overwrite another device's identity. |
| `settings` | `backup_enabled` | Backup switch of this machine. |

Changes that only touch left-out columns write no outbox row at all: failed logins and lockout resets, `enable_sync`, `disable_sync`, `set_backup_enabled`, `ensure_device_id`. `adopt_restaurant_id` (value came from the cloud) and `backfill_restaurant_id` (existing data is uploaded by the sync phase's initial snapshot) are not queued either.

## Push order

Rows are pushed in `sync_queue.id` order. Order in which each operation queues its rows:

- **Checkout:** `sales` row, then its `sale_items` (parent first).
- **Reversal and settlement:** `sales` updates only.
- **Month closing, save draft:** header, then lines (parent first).
- **Month closing, close:** lines, then header (**child first**).
- **Month closing, reopen:** header, then its `raw_material_closing_audit` row.
- **First-run setup:** `settings` (update), then the admin `users` row (insert).
- **Change password (P1-89):** one `users` row (update) carrying the new `password_hash`; never the password. A refused change (wrong current password, too short) queues nothing.

Only "close" queues a child before its parent. The receiving side (S14 Postgres rules) must therefore apply a push batch in one transaction with foreign keys checked at the end (deferred), or accept lines whose header already exists from the earlier draft push. In practice the header was queued when the draft was first saved, so the parent normally exists already; do not rely on that for a first push of old data.

## Tables

### `settings`

One row per restaurant (`id` is always 1). Only restaurant-wide columns travel.

| Key | Type | Notes |
|---|---|---|
| `id` | integer | primary key (always 1) |
| `restaurant_name` | text |  |
| `currency` | text |  |
| `currency_scale` | integer |  |
| `restaurant_id` | text |  |
| `is_initialized` | integer | 0 or 1 |
| `created_at` | text |  |
| `updated_at` | text |  |

### `users`

`password_hash` is the bcrypt hash, never the password. `role` is `admin` or `staff`.

| Key | Type | Notes |
|---|---|---|
| `id` | text | primary key |
| `username` | text |  |
| `password_hash` | text |  |
| `full_name` | text |  |
| `role` | text |  |
| `is_active` | integer | 0 or 1 |
| `created_at` | text |  |
| `updated_at` | text |  |
| `restaurant_id` | text |  |
| `device_id` | text |  |
| `deleted_at` | text | null while live |

### `waiters`

Soft-deleted with `deleted_at`; the UI deactivates with `is_active`.

| Key | Type | Notes |
|---|---|---|
| `id` | text | primary key |
| `full_name` | text |  |
| `phone` | text |  |
| `profile_photo` | text |  |
| `is_active` | integer | 0 or 1 |
| `created_at` | text |  |
| `updated_at` | text |  |
| `restaurant_id` | text |  |
| `device_id` | text |  |
| `deleted_at` | text | null while live |

### `categories`

Name is unique among live rows only.

| Key | Type | Notes |
|---|---|---|
| `id` | text | primary key |
| `name` | text |  |
| `description` | text |  |
| `created_at` | text |  |
| `updated_at` | text |  |
| `restaurant_id` | text |  |
| `device_id` | text |  |
| `deleted_at` | text | null while live |

### `items`

`type` is `ready_made` (needs `purchase_cost`) or `cookable` (`purchase_cost` null).

| Key | Type | Notes |
|---|---|---|
| `id` | text | primary key |
| `category_id` | text | references categories.id |
| `name` | text |  |
| `type` | text |  |
| `purchase_cost` | integer | minor units |
| `selling_price` | integer | minor units |
| `is_active` | integer | 0 or 1 |
| `created_at` | text |  |
| `updated_at` | text |  |
| `restaurant_id` | text |  |
| `device_id` | text |  |
| `deleted_at` | text | null while live |

### `raw_materials`

Name is unique among live rows only.

| Key | Type | Notes |
|---|---|---|
| `id` | text | primary key |
| `name` | text |  |
| `unit` | text |  |
| `is_active` | integer | 0 or 1 |
| `created_at` | text |  |
| `updated_at` | text |  |
| `restaurant_id` | text |  |
| `device_id` | text |  |
| `deleted_at` | text | null while live |

### `raw_material_purchases`

Use `total_cost`, never `quantity * unit_cost` (a unit cost can be rounded). `quantity` is a stock amount, not money.

| Key | Type | Notes |
|---|---|---|
| `id` | text | primary key |
| `raw_material_id` | text | references raw_materials.id |
| `quantity` | number |  |
| `unit_cost` | integer | minor units |
| `total_cost` | integer | minor units |
| `supplier` | text |  |
| `purchase_date` | text |  |
| `note` | text |  |
| `created_at` | text |  |
| `updated_at` | text |  |
| `restaurant_id` | text |  |
| `device_id` | text |  |
| `deleted_at` | text | null while live |

### `raw_material_month_closings`

`status` is `draft` or `closed`; `closed_at` is set exactly when closed.

| Key | Type | Notes |
|---|---|---|
| `id` | text | primary key |
| `period_month` | text |  |
| `status` | text |  |
| `created_at` | text |  |
| `updated_at` | text |  |
| `closed_at` | text |  |
| `restaurant_id` | text |  |
| `device_id` | text |  |
| `deleted_at` | text | null while live |

### `raw_material_month_closing_lines`

Quantities are stock amounts (REAL), `*_value` columns are money. `remaining_quantity` and `closing_value` are both null (uncounted) or both set.

| Key | Type | Notes |
|---|---|---|
| `id` | text | primary key |
| `closing_id` | text | references raw_material_month_closings.id |
| `raw_material_id` | text | references raw_materials.id |
| `opening_quantity` | number |  |
| `opening_value` | integer | minor units |
| `purchased_quantity` | number |  |
| `purchased_value` | integer | minor units |
| `remaining_quantity` | number |  |
| `closing_value` | integer | minor units |
| `restaurant_id` | text |  |
| `device_id` | text |  |
| `deleted_at` | text | null while live |
| `updated_at` | text |  |

### `raw_material_closing_audit`

Append-only record of reopenings; `action` is always `reopen`, `reason` has at least 5 characters.

| Key | Type | Notes |
|---|---|---|
| `id` | text | primary key |
| `closing_id` | text | references raw_material_month_closings.id |
| `action` | text |  |
| `reason` | text |  |
| `recorded_at` | text |  |
| `restaurant_id` | text |  |
| `device_id` | text |  |
| `deleted_at` | text | null while live |
| `updated_at` | text |  |

### `expenses`

`amount` is always above 0.

| Key | Type | Notes |
|---|---|---|
| `id` | text | primary key |
| `category` | text |  |
| `description` | text |  |
| `amount` | integer | minor units |
| `expense_date` | text |  |
| `note` | text |  |
| `created_at` | text |  |
| `updated_at` | text |  |
| `restaurant_id` | text |  |
| `device_id` | text |  |
| `deleted_at` | text | null while live |

### `sales`

Totals are integer minor units. A reversal sets `is_reversed` and `reversed_at`; a settlement sets `is_settled` and `settled_at`. Both are `update` operations.

| Key | Type | Notes |
|---|---|---|
| `id` | text | primary key |
| `waiter_id` | text | references waiters.id |
| `user_id` | text | references users.id (nullable) |
| `total_quantity` | integer |  |
| `total_amount` | integer | minor units |
| `total_cost` | integer | minor units |
| `total_profit` | integer | minor units |
| `payment_method` | text |  |
| `is_settled` | integer | 0 or 1 |
| `settled_at` | text |  |
| `note` | text |  |
| `created_at` | text |  |
| `updated_at` | text |  |
| `is_reversed` | integer | 0 or 1 |
| `reversed_at` | text |  |
| `restaurant_id` | text |  |
| `device_id` | text |  |
| `deleted_at` | text | null while live |

### `sale_items`

Written together with their sale; there is no edit after that. `unit_cost` is null for cookable items.

| Key | Type | Notes |
|---|---|---|
| `id` | text | primary key |
| `sale_id` | text | references sales.id |
| `item_id` | text | references items.id |
| `item_name` | text |  |
| `item_type` | text |  |
| `quantity` | integer |  |
| `unit_price` | integer | minor units |
| `unit_cost` | integer | minor units |
| `line_total` | integer | minor units |
| `line_cost` | integer | minor units |
| `created_at` | text |  |
| `restaurant_id` | text |  |
| `device_id` | text |  |
| `deleted_at` | text | null while live |
| `updated_at` | text |  |

## Server apply rules (Postgres `push_changes`, P2-13)

Implemented in `postgres/013_push_apply_master.sql` for `waiters`, `categories`, `items` (served by `push_apply_master` since 018) and, from `postgres/018_closed_month_rule.sql`, for `raw_materials`, `raw_material_purchases` and `raw_material_month_closings` (header only, `push_apply_materials`); `push_apply_entry` is a dispatcher between them. and, from `postgres/019_settlement_once.sql`, for `sales` and `sale_items` (`push_apply_sales`). `expenses` is applied from `postgres/021_finalized_financials.sql` (`push_apply_expenses`). `users` is applied from `postgres/023_users_password_rule.sql` (`push_apply_users`): the bcrypt hash must be well formed, a hash change needs a strictly newer `updated_at` (a tie or a `delete` entry cannot change it; codes `invalid_password_hash`, `password_change_not_allowed`), and a trigger refuses any direct UPDATE of `users.password_hash`. The other 3 tables (closing lines, closing audit, settings) answer `not_implemented` until their apply is written.

- Insert and update are the same operation (upsert of the full snapshot by id). `delete` means "mark deleted" and must carry `deleted_at`.
- `restaurant_id` is taken from the batch; `device_id` from the payload, else from the batch. An id that already exists under another restaurant is refused (`id_belongs_to_other_restaurant`).
- Last write wins on `updated_at`: older than the stored row -> `ignored` / `older_than_server`; newer or equal -> applied. On equal timestamps the entry that arrives later wins (pushes are serialised per restaurant, same order as `change_log.seq`).
- Per-entry result codes: `invalid_entry` (shape, checked in 012), `invalid_value` (missing/wrong type, CHECK, NOT NULL), `unknown_category`, `unique_conflict` (e.g. a live category with the same name), `id_belongs_to_other_restaurant`, `not_implemented`. One failing entry never aborts the batch.
- Times without an offset are read as UTC; booleans accept 0/1; money must be a JSON integer (19.99 is refused).
- Idempotent (P2-14, `postgres/014_push_idempotent.sql`): an entry that leaves the stored row exactly as it is writes nothing and answers `ignored` / `already_applied`. The key is table + id + the full snapshot; same `updated_at` with different content is a tie, not a replay. The client may mark the outbox row synced for both `ignored` codes.
- Change log (P2-15, `postgres/015_change_log_write.sql`): every `applied` entry is appended to `change_log` (new `seq`, batch order) and the result carries `seq`. `ignored` and `error` entries are never logged. The logged payload is the pushed snapshot plus `restaurant_id` (batch), `device_id` (payload or batch) and a lower-case `id`.
- Pull (P2-16, `postgres/016_pull_changes.sql`): `pull_changes(restaurant_id, device_id, since, limit=500, include_own=false)` returns `{ok, next_cursor, has_more, latest_seq, count, changes:[{seq, table_name, record_id, op, payload, device_id, created_at}]}` in seq order. A page scans `limit` log rows and may return fewer (or zero) changes because the caller's own are skipped: keep pulling with `since = next_cursor` while `has_more`. A device that applies pulled changes must use the same last-write-wins rule as the server (newer or equal `updated_at` wins) and treat `delete` as mark-deleted. Pulling registers the device (a new device pulls before it pushes) and records `last_cursor`.
- Tenant rules (P2-17, `docs/TENANT_AUDIT.md`): `restaurant_id` always comes from the batch/arguments. A payload `device_id` is kept only if that device belongs to the same restaurant, otherwise the pushing device is stamped; `change_log.device_id` is always the pushing device.
- Closed-month rule (P2-18, `postgres/018_closed_month_rule.sql`): a purchase dated in a `closed` month of the same restaurant is refused with `error` / `month_closed` (insert: the new date's month; update, soft delete and `delete`: the stored date's month and the new one). The month is the Ethiopia-time month: instant + 3 hours, as in the local trigger. An exact replay of an already applied entry stays `ignored` / `already_applied` even after the month closed. Reopening is a newer closing snapshot with status `draft`. `month_closed` is permanent for that entry: the client must not retry it blindly. Other new codes: `unknown_material` (raw_material_id missing or of another restaurant; push the material first).
- Settle once (P2-19, `postgres/019_settlement_once.sql`): settlement is sticky. If the stored sale is already settled, a later entry cannot change `is_settled`/`settled_at`: the first settlement to arrive is kept. When nothing else differs the answer is `ignored` / `already_settled` (nothing written, nothing logged; safe to mark synced). When the entry carries other changes they are applied and the logged `change_log` payload is the merged row (stored `settled_at`), so a device that pulls it gets the same settlement as the server. Settlement can never be undone by sync. `is_settled` requires `settled_at` and vice versa. New codes: `already_settled`, `unknown_waiter`, `unknown_user`, `unknown_sale`, `unknown_item`. A pulling device must apply the same sticky rule: never overwrite a local settled sale's `settled_at` with another one.
- Reversal (P2-20, `postgres/020_reversal_rule.sql`): a NEW reversal is refused with `reversal_window_expired` when `reversed_at - created_at >= 24 hours` (same limit as the local `REVERSAL_WINDOW_HOURS`); the window uses the entry's own `reversed_at`, never the server clock, so offline devices may sync late. `created_at` of a stored sale cannot change (`invalid_value`). Reversal is sticky like settlement: a later entry cannot undo it or move `reversed_at`; nothing else differs -> `ignored` / `already_reversed`. `is_reversed` requires `reversed_at` and vice versa. `reversal_window_expired` is permanent for that entry: the client must not retry it. A pulling device must apply the same sticky rule for `is_reversed`/`reversed_at`.
- Finalized financials (P2-21, `postgres/021_finalized_financials.sql`): in a month that is `closed` for the restaurant (Ethiopia-time month, as in 018) these are refused with `error` / `month_closed`: a sale or expense that is not stored yet; any change of a stored sale's `total_amount`, `total_cost`, `total_profit`, `is_reversed`, `created_at` or `deleted_at`; any change of a stored expense (insert, update, soft delete, `delete`, or moving `expense_date` into or out of the month); creating or changing a `sale_items` line whose sale is in the month. Settlement and non-financial sale columns (note, payment method, quantity, waiter) are still applied. An exact replay stays `ignored` / `already_applied`. `month_closed` is permanent for that entry (do not retry blindly); reopening is a newer closing snapshot with status draft. Expenses need `category`, integer `amount` > 0 and `expense_date`. Timestamps: only a date, a date-time (read as UTC) or a date-time with an explicit offset are accepted; `infinity`, `now`, `yesterday` and the like are `invalid_value`.
- No hard deletes (P2-22, `postgres/022_no_hard_deletes.sql`): rows of the synced tables are never physically deleted in the cloud; a removal is a `delete` entry (or an update) that sets `deleted_at`. A direct `DELETE` or `TRUNCATE` is refused (SQLSTATE 23000), even for the owner role.
- Retention (P5-10b, `postgres/026_change_log_retention.sql`): `compact_change_log` removes `change_log` rows that a later row for the same table + record has replaced, that are older than `keep_days` (default 30) and that every recently seen device has already pulled. The newest row of each record (tombstones included) is never removed, so a pull from any cursor, including 0, still yields the current snapshot of every record; clients must keep treating each pulled row as a full snapshot (they already do).
- Storage size (P5-11, `postgres/027_storage_usage.sql`): `storage_usage()` returns `{ok, database_bytes, change_log_bytes, server_time}` for the whole database; the app warns at 70 % and 90 % of its 2 GB limit. It is read only and never part of a sync payload.
