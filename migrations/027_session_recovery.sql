CREATE TABLE session_event_heads (
    session_id TEXT PRIMARY KEY REFERENCES sessions(session_id) ON DELETE CASCADE,
    committed_sequence INTEGER NOT NULL CHECK (committed_sequence >= 0)
);

INSERT INTO session_event_heads(session_id, committed_sequence)
SELECT session_id, MAX(sequence) FROM events
WHERE typeof(sequence) = 'integer' AND sequence > 0 GROUP BY session_id;

CREATE TRIGGER track_committed_session_event AFTER INSERT ON events
WHEN typeof(NEW.sequence) = 'integer' AND NEW.sequence > 0
BEGIN
    INSERT INTO session_event_heads(session_id, committed_sequence)
    VALUES(NEW.session_id, NEW.sequence)
    ON CONFLICT(session_id) DO UPDATE SET
        committed_sequence = MAX(committed_sequence, excluded.committed_sequence);
END;

CREATE TABLE session_recovery (
    session_id TEXT PRIMARY KEY REFERENCES sessions(session_id) ON DELETE CASCADE,
    state TEXT NOT NULL CHECK (state IN ('RecoveryError', 'Recovering', 'Active')),
    revision INTEGER NOT NULL CHECK (revision > 0),
    issue_code TEXT NOT NULL,
    sequence INTEGER,
    prior_state TEXT NOT NULL CHECK (prior_state IN ('Active', 'Idle', 'Archived')),
    repair_from_revision INTEGER,
    updated_at TEXT NOT NULL
);
