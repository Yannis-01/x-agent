-- Only a writer holding the corresponding OS lease can change its open spans.
CREATE TABLE IF NOT EXISTS writers (
    slot INTEGER PRIMARY KEY,
    traces BLOB,
    logs BLOB,
    resource BLOB NOT NULL,
    scope BLOB NOT NULL
);
CREATE TABLE IF NOT EXISTS open_spans (
    owner INTEGER NOT NULL,
    trace BLOB NOT NULL,
    span BLOB NOT NULL,
    observed INTEGER NOT NULL,
    body BLOB NOT NULL,
    PRIMARY KEY (owner, trace, span)
) WITHOUT ROWID;

-- owner 0 is a backlog awaiting an activation with matching credentials.
CREATE TABLE IF NOT EXISTS outbox (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    owner INTEGER NOT NULL,
    signal INTEGER NOT NULL,
    route BLOB NOT NULL,
    created INTEGER NOT NULL,
    retry_at INTEGER NOT NULL DEFAULT 0,
    body BLOB NOT NULL
);
CREATE INDEX IF NOT EXISTS dispatch ON outbox(owner, route, id);
CREATE INDEX IF NOT EXISTS expiry ON outbox(created);
CREATE INDEX IF NOT EXISTS oldest ON outbox(signal, id);

-- Separate quotas keep a failed exporter from filling the others' queues.
CREATE TABLE IF NOT EXISTS usage (
    signal INTEGER PRIMARY KEY,
    bytes INTEGER NOT NULL,
    batches INTEGER NOT NULL
);
CREATE TRIGGER IF NOT EXISTS enqueued AFTER INSERT ON outbox BEGIN
    INSERT INTO usage VALUES (NEW.signal, length(NEW.body), 1)
    ON CONFLICT(signal) DO UPDATE SET bytes=bytes+excluded.bytes, batches=batches+1;
END;
CREATE TRIGGER IF NOT EXISTS removed AFTER DELETE ON outbox BEGIN
    UPDATE usage SET bytes=bytes-length(OLD.body), batches=batches-1 WHERE signal=OLD.signal;
END;
PRAGMA user_version = 1;
