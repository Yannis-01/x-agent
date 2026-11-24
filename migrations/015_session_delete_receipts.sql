CREATE TABLE IF NOT EXISTS session_delete_challenges (
    session_id TEXT PRIMARY KEY REFERENCES sessions(session_id) ON DELETE CASCADE,
    command_digest TEXT NOT NULL,
    view_digest TEXT NOT NULL,
    token_digest BLOB NOT NULL CHECK(length(token_digest) = 32),
    expires_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS session_delete_challenges_expiry
    ON session_delete_challenges(expires_at);

CREATE TABLE IF NOT EXISTS session_delete_receipts (
    session_id TEXT PRIMARY KEY,
    command_digest TEXT NOT NULL,
    token_digest BLOB NOT NULL CHECK(length(token_digest) = 32),
    resulting_version INTEGER NOT NULL,
    expires_at INTEGER NOT NULL
);

CREATE TRIGGER IF NOT EXISTS prevent_deleted_session_identity_reuse
BEFORE INSERT ON sessions
WHEN EXISTS (SELECT 1 FROM session_delete_receipts WHERE session_id = NEW.session_id)
BEGIN
    SELECT RAISE(ABORT, 'constraint failed: session identity was deleted');
END;
