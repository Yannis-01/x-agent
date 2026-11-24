CREATE TABLE IF NOT EXISTS session_create_receipts (
    owner_id TEXT NOT NULL,
    idempotency_key TEXT NOT NULL,
    request_id TEXT NOT NULL,
    session_id TEXT NOT NULL REFERENCES sessions(session_id),
    workspace_id TEXT NOT NULL REFERENCES workspaces(workspace_id),
    title TEXT NOT NULL,
    config_profile TEXT NOT NULL,
    PRIMARY KEY (owner_id, idempotency_key)
);
