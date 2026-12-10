-- P1-73: the last synced tables without updated_at. Nullable because ADD COLUMN
-- cannot default to datetime('now'); the triggers fill it. A value set
-- explicitly by the writer is kept.

ALTER TABLE raw_material_month_closing_lines ADD COLUMN updated_at TEXT;
UPDATE raw_material_month_closing_lines SET updated_at = (SELECT c.updated_at FROM raw_material_month_closings c WHERE c.id = raw_material_month_closing_lines.closing_id);
CREATE TRIGGER trg_rm_closing_lines_inserted_at AFTER INSERT ON raw_material_month_closing_lines
FOR EACH ROW WHEN NEW.updated_at IS NULL
BEGIN
    UPDATE raw_material_month_closing_lines SET updated_at = datetime('now') WHERE id = NEW.id;
END;
CREATE TRIGGER trg_rm_closing_lines_updated_at AFTER UPDATE ON raw_material_month_closing_lines
FOR EACH ROW WHEN NEW.updated_at IS OLD.updated_at
BEGIN
    UPDATE raw_material_month_closing_lines SET updated_at = datetime('now') WHERE id = NEW.id;
END;

ALTER TABLE raw_material_closing_audit ADD COLUMN updated_at TEXT;
UPDATE raw_material_closing_audit SET updated_at = recorded_at;
CREATE TRIGGER trg_rm_closing_audit_inserted_at AFTER INSERT ON raw_material_closing_audit
FOR EACH ROW WHEN NEW.updated_at IS NULL
BEGIN
    UPDATE raw_material_closing_audit SET updated_at = datetime('now') WHERE id = NEW.id;
END;
CREATE TRIGGER trg_rm_closing_audit_updated_at AFTER UPDATE ON raw_material_closing_audit
FOR EACH ROW WHEN NEW.updated_at IS OLD.updated_at
BEGIN
    UPDATE raw_material_closing_audit SET updated_at = datetime('now') WHERE id = NEW.id;
END;

ALTER TABLE sale_items ADD COLUMN updated_at TEXT;
UPDATE sale_items SET updated_at = created_at;
CREATE TRIGGER trg_sale_items_inserted_at AFTER INSERT ON sale_items
FOR EACH ROW WHEN NEW.updated_at IS NULL
BEGIN
    UPDATE sale_items SET updated_at = datetime('now') WHERE id = NEW.id;
END;
CREATE TRIGGER trg_sale_items_updated_at AFTER UPDATE ON sale_items
FOR EACH ROW WHEN NEW.updated_at IS OLD.updated_at
BEGIN
    UPDATE sale_items SET updated_at = datetime('now') WHERE id = NEW.id;
END;
