CREATE TABLE transcript_session_model_selections (
    session_id TEXT NOT NULL CHECK(length(session_id) > 0),
    session_created_at_ms INTEGER NOT NULL CHECK(session_created_at_ms >= 0),
    provider_id TEXT NOT NULL CHECK(length(provider_id) > 0),
    model_id TEXT NOT NULL CHECK(length(model_id) > 0),
    PRIMARY KEY (session_id, session_created_at_ms)
);
