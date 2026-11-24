CREATE TABLE IF NOT EXISTS approval_renewal_receipts (
    previous_approval_id TEXT PRIMARY KEY REFERENCES approval_requests(approval_id) ON DELETE CASCADE,
    new_approval_id TEXT NOT NULL UNIQUE REFERENCES approval_requests(approval_id) ON DELETE CASCADE,
    request_id TEXT NOT NULL,
    idempotency_key TEXT NOT NULL,
    suspended_version INTEGER NOT NULL,
    waiting_version INTEGER NOT NULL
);
