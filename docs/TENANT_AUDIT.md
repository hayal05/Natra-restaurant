# Tenant audit (P2-17)

Rule: nothing a caller sends can read, write or influence another restaurant's data. `restaurant_id` always comes from the batch/arguments, never from a payload; every query that touches restaurant data is filtered or checked by it. Result of the audit of every function in `postgres/012`-`016`, fixed in `postgres/017_tenant_restrict.sql`, tested in `tests/017_tenant_restrict_test.sql` (which also scans the catalog: any function that reads `change_log` or `devices` must mention `restaurant_id`).

| Function | How it is restricted |
|---|---|
| `push_changes` | restaurant from the batch; advisory lock per restaurant; a device id registered to another restaurant is refused before any write; log rows are written with the batch restaurant. |
| `push_validate_entry` | payload `restaurant_id` must be absent/null or equal the batch (settings must carry it). |
| `push_apply_entry` | looks the id up, refuses an id owned by another restaurant; `category_id` must exist in THIS restaurant; upsert `DO UPDATE` only fires when `restaurant_id` matches; if nothing changed it re-checks the owner (017). |
| `push_effective_device` (017) | a payload `device_id` counts (for the row and the logged payload) only if registered to this restaurant, else the pushing device is stamped. `change_log.device_id` is always the pushing device, so a forged id can never hide changes from a device in `pull_changes`. |
| `push_row_restaurant` (017) | read-only owner lookup. |
| `push_pl_*` | pure payload readers, no table access. |
| `pull_changes` | filters `change_log` by the restaurant argument; the device must belong to it; unknown restaurant refused. |
| `schema_version` | no tenant data. |
| `push_apply_entry` (018) | dispatcher only: no table access; routes by table name. |
| `push_apply_master` (018) | the 017 `push_apply_entry`, renamed; restrictions as described above. |
| `push_apply_materials` (018) | same pattern for `raw_materials`, `raw_material_purchases`, `raw_material_month_closings`: id owner checked before any write, upsert `DO UPDATE` only on the same `restaurant_id`, zero-row result re-checks the owner, a purchase's `raw_material_id` must exist in THIS restaurant (`unknown_material`), the closed-month rule only looks at THIS restaurant's closings. |
| `push_month_is_closed` (018) | filters `raw_material_month_closings` by the restaurant argument. |
| `push_row_restaurant` (018) | owner lookup, now also for the 3 material tables. |
| `push_pl_double` (018) | pure payload reader. |
| `push_apply_sales` (019) | `sales` / `sale_items`: id owner checked before any write, upsert `DO UPDATE` only on the same `restaurant_id`, zero-row result re-checks the owner; waiter, user, sale and item references must exist in THIS restaurant; the settlement merge reads only the row of that id. |
| `push_apply_sales` (020) | replaces the 019 version; same restrictions plus: the window is computed from the stored `created_at` of the row of that id only. |
| `push_apply_sales` (021) | replaces the 020 version; same restrictions plus: the closed-month check uses `push_month_is_closed(p_restaurant, ...)` (this restaurant's closings only) and the parent sale of a line is looked up by id and the batch restaurant. |
| `push_apply_expenses` (021) | `expenses`: id owner checked before any write, upsert `DO UPDATE` only on the same `restaurant_id`, zero-row result re-checks the owner; the closed-month check is per restaurant. |
| `push_row_restaurant` (019) | owner lookup, now also `sales` and `sale_items`. |
| `push_changes` (019) | unchanged tenant logic; the optional `log_payload` from an apply replaces only the payload of the row being logged for the batch's restaurant. |
| `push_apply_users` (023) | `users`: id owner checked before any write, upsert `DO UPDATE` only on the same `restaurant_id`, zero-row result re-checks the owner; the username unique index is per restaurant; the password-hash rules read only the row of that id. |
| `push_row_restaurant` (023) | owner lookup, now also `users`. |
| `users_password_guard` (023) | trigger function on `users`; reads only OLD/NEW of the row being updated. |
| `compact_change_log` (026) | deletes only rows of the restaurant argument; the device must be registered to that restaurant (else `unknown_device` / `device_belongs_to_other_restaurant`); the cutoff only looks at that restaurant's devices. Mentions `restaurant_id` in every query on `change_log` and `devices` (the catalog audit of the 017 test still holds). |
| `storage_usage` (027) | no argument and no tenant data: returns only the size of the whole database and of `change_log` in bytes (the quota is shared by every restaurant in it). No restaurant id, row count, name or payload is read or returned; the test scans the answer for any. |

Known limits (by design, DECISIONS): the shared app credential can name any restaurant id; a restaurant id is a secret-ish UUID7 known only to its devices. A stronger model (per-restaurant secret checked in every function) is a later option. Tables added later (P2-18+ rules, apply for the other 10 tables) must follow the same pattern: owner check before write, FK targets looked up with `restaurant_id`, and be added to this table.
