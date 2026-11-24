CREATE TABLE IF NOT EXISTS http_approval_bindings (
    approval_id TEXT PRIMARY KEY REFERENCES approval_requests(approval_id) ON DELETE CASCADE,
    turn_state_version INTEGER NOT NULL,
    binding_digest TEXT NOT NULL,
    decision_idempotency_key TEXT,
    decision_digest TEXT
);
