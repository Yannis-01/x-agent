CREATE TABLE custom_provider_models_cache (
    cache_key TEXT PRIMARY KEY NOT NULL CHECK (length(cache_key) = 64),
    models TEXT NOT NULL CHECK (json_valid(models) AND json_type(models) = 'array'),
    fetched_at TEXT NOT NULL CHECK (julianday(fetched_at) IS NOT NULL)
);
