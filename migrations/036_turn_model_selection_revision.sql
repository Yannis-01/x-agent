ALTER TABLE session_model_selections ADD COLUMN revision INTEGER NOT NULL DEFAULT 1 CHECK (revision > 0);
ALTER TABLE turn_admission_receipts ADD COLUMN requested_model_json TEXT;
ALTER TABLE turn_model_bindings ADD COLUMN selection_revision INTEGER CHECK (selection_revision > 0);
ALTER TABLE turn_model_bindings ADD COLUMN selection_source TEXT;
CREATE TABLE session_model_switch_history (
    event_id TEXT PRIMARY KEY REFERENCES events(event_id) ON DELETE CASCADE,
    from_provider_id TEXT,
    from_model_id TEXT
);
