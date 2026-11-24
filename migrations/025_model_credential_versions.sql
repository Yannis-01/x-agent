-- 业务库仅保存模型凭据的版本与选版回执。值在系统凭据库中。
CREATE TABLE IF NOT EXISTS model_credential_versions (
    version TEXT PRIMARY KEY CHECK(length(version) = 32),
    scope TEXT NOT NULL CHECK(length(scope) = 64),
    state TEXT NOT NULL CHECK(state IN ('staged','active','retained','deleting','deleted')),
    previous_version TEXT REFERENCES model_credential_versions(version),
    request_key TEXT NOT NULL CHECK(length(request_key) = 64),
    confirmation_hash TEXT NOT NULL UNIQUE CHECK(length(confirmation_hash) = 64),
    actor TEXT NOT NULL,
    staged_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    published_at TEXT,
    UNIQUE(scope, request_key)
);
CREATE UNIQUE INDEX IF NOT EXISTS model_credentials_active_scope
    ON model_credential_versions(scope) WHERE state = 'active';
CREATE INDEX IF NOT EXISTS model_credentials_scope_state
    ON model_credential_versions(scope, state);
