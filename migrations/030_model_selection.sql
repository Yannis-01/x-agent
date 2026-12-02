CREATE TABLE session_model_selections (
    session_id TEXT PRIMARY KEY REFERENCES sessions(session_id) ON DELETE CASCADE,
    provider_id TEXT NOT NULL CHECK(length(provider_id) > 0),
    model_id TEXT NOT NULL CHECK(length(model_id) > 0)
);

CREATE TABLE turn_model_bindings (
    turn_id TEXT PRIMARY KEY REFERENCES turn_text_provider_bindings(turn_id) ON DELETE CASCADE,
    provider_id TEXT NOT NULL CHECK(length(provider_id) > 0),
    model_id TEXT NOT NULL CHECK(length(model_id) > 0)
);
