CREATE TABLE personal_default_models (
    owner_id TEXT PRIMARY KEY NOT NULL CHECK(length(owner_id) > 0),
    provider_id TEXT NOT NULL CHECK(length(provider_id) > 0),
    model_id TEXT NOT NULL CHECK(length(model_id) > 0)
);
