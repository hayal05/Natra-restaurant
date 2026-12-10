# Hard `DELETE` checklist (P1-70)

Searched `src-tauri/src` for `DELETE FROM`. Test code and migrations are excluded.

- [x] `services/month_closing_service.rs`, `save_draft`: deleted all `raw_material_month_closing_lines` of a draft, then reinserted them. Replaced in P1-71 by an upsert.

No other service or command hard-deletes rows. `ON DELETE CASCADE` clauses remain in the schema but only fire on a hard delete of the parent.
