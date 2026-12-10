-- P1-74: synced rows now have UUID ids, so the outbox record_id becomes TEXT.
-- SQLite cannot change a column type, so the table is rebuilt.
CREATE TABLE sync_queue_new (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,  -- push order
    table_name      TEXT NOT NULL,
    record_id       TEXT NOT NULL CHECK (length(record_id) > 0),
    operation       TEXT NOT NULL CHECK (operation IN ('insert', 'update', 'delete')),
    payload         TEXT,
    status          TEXT NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'synced', 'failed')),
    attempts        INTEGER NOT NULL DEFAULT 0,
    last_error      TEXT,
    created_at      TEXT NOT NULL DEFAULT (datetime('now')),
    synced_at       TEXT
);
INSERT INTO sync_queue_new
    SELECT id, table_name, CAST(record_id AS TEXT), operation, payload, status,
           attempts, last_error, created_at, synced_at
    FROM sync_queue;
DROP TABLE sync_queue;
ALTER TABLE sync_queue_new RENAME TO sync_queue;
CREATE INDEX idx_sync_queue_status ON sync_queue(status);
CREATE INDEX idx_sync_queue_table_record ON sync_queue(table_name, record_id);
