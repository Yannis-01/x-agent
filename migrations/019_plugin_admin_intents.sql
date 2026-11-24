CREATE TABLE IF NOT EXISTS plugin_admin_intents (
    intent_key TEXT PRIMARY KEY NOT NULL,
    command_digest TEXT NOT NULL,
    confirmation_digest TEXT NOT NULL,
    subject_id TEXT NOT NULL,
    device_id TEXT,
    action TEXT NOT NULL CHECK (action IN ('upgrade', 'rollback', 'disable')),
    plugin_id TEXT NOT NULL,
    target_version TEXT NOT NULL,
    package_sha256 TEXT NOT NULL,
    expected_revision TEXT NOT NULL,
    resulting_revision TEXT,
    receipt_json TEXT,
    rejection_code TEXT CHECK (rejection_code IN ('not_found', 'conflict', 'denied', 'unavailable')),
    created_at TEXT NOT NULL,
    CHECK ((receipt_json IS NULL) = (resulting_revision IS NULL)),
    CHECK (rejection_code IS NULL OR receipt_json IS NULL)
);

CREATE UNIQUE INDEX IF NOT EXISTS plugin_admin_pending_route
    ON plugin_admin_intents(plugin_id) WHERE resulting_revision IS NULL AND rejection_code IS NULL;

CREATE INDEX IF NOT EXISTS plugin_admin_route_history ON plugin_admin_intents(plugin_id);
