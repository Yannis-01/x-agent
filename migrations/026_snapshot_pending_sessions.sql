-- 将每个 Session 已提交的待检查头与事件一起保存。
CREATE TABLE IF NOT EXISTS snapshot_pending_sessions (
    session_id TEXT PRIMARY KEY REFERENCES sessions(session_id) ON DELETE CASCADE,
    last_sequence INTEGER NOT NULL CHECK(last_sequence > 0)
);

INSERT OR IGNORE INTO snapshot_pending_sessions(session_id, last_sequence)
SELECT session_id, MAX(sequence)
FROM events e
GROUP BY session_id
HAVING MAX(sequence) > COALESCE(
    (SELECT MAX(last_sequence) FROM snapshots WHERE session_id = e.session_id), 0
);

CREATE TRIGGER IF NOT EXISTS events_snapshot_pending
AFTER INSERT ON events
WHEN NEW.sequence > 0
BEGIN
    INSERT INTO snapshot_pending_sessions(session_id, last_sequence)
    VALUES(NEW.session_id, NEW.sequence)
    ON CONFLICT(session_id) DO UPDATE SET last_sequence = MAX(last_sequence, excluded.last_sequence);
END;
