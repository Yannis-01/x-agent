CREATE TABLE IF NOT EXISTS session_artifact_gc_jobs (
    artifact_id TEXT PRIMARY KEY CHECK(length(artifact_id) = 64),
    content_digest TEXT NOT NULL CHECK(length(content_digest) = 64),
    eligible_at TEXT NOT NULL,
    state TEXT NOT NULL CHECK(state IN ('Pending', 'Claimed')),
    attempts INTEGER NOT NULL DEFAULT 0 CHECK(attempts >= 0)
);
CREATE INDEX IF NOT EXISTS session_artifact_gc_jobs_schedule
    ON session_artifact_gc_jobs(state, eligible_at);
