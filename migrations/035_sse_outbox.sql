CREATE TABLE sse_outbox (
    source_sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    source_id TEXT NOT NULL UNIQUE,
    session_id TEXT NOT NULL,
    directory TEXT NOT NULL,
    owner_id TEXT NOT NULL,
    event_type TEXT NOT NULL,
    payload TEXT NOT NULL,
    committed_event_id TEXT,
    committed_event_json TEXT,
    committed_at TEXT
);
CREATE INDEX idx_sse_outbox_pending ON sse_outbox(source_sequence) WHERE committed_event_id IS NULL;
ALTER TABLE event_backlog ADD COLUMN source_id TEXT;
ALTER TABLE event_backlog ADD COLUMN source_sequence INTEGER;
CREATE UNIQUE INDEX idx_backlog_source ON event_backlog(source_id) WHERE source_id IS NOT NULL;
