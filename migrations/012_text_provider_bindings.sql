CREATE TABLE IF NOT EXISTS turn_text_provider_bindings (
    turn_id TEXT PRIMARY KEY REFERENCES turns(turn_id) ON DELETE CASCADE,
    plugin_id TEXT NOT NULL,
    plugin_version TEXT NOT NULL,
    config_digest TEXT NOT NULL CHECK(length(config_digest) = 64)
);
