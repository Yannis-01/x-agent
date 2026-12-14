-- Legacy transactional sessions have no JSONL transcript. Keep their model and
-- optimistic revision on the session itself, in the same transaction as Turn admission.
ALTER TABLE sessions ADD COLUMN metadata_json TEXT NOT NULL DEFAULT '{}'
    CHECK (json_valid(metadata_json) AND json_type(metadata_json) = 'object');
UPDATE sessions
SET metadata_json = json_object('model_selection', json_object(
    'current_model', json_object('version', 2, 'provider_id', saved.provider_id, 'model_id', saved.model_id),
    'revision', saved.revision))
FROM session_model_selections AS saved
WHERE sessions.session_id = saved.session_id;
DROP TABLE session_model_selections;

-- SQLite cannot append MetadataChanged events. Hand off the old values once,
-- keyed by session incarnation. Only the upgrade importer consumes these rows.
CREATE TABLE pending_session_meta_imports (
    session_id TEXT NOT NULL,
    session_created_at_ms INTEGER NOT NULL,
    plugin_name TEXT NOT NULL,
    name TEXT NOT NULL,
    value TEXT NOT NULL CHECK (json_valid(value)),
    PRIMARY KEY (session_id, session_created_at_ms, plugin_name, name)
);
INSERT INTO pending_session_meta_imports
SELECT session_id, session_created_at_ms, 'model_selection', 'current_model',
       json_patch(json_object('version', 2, 'provider_id', provider_id, 'model_id', model_id),
                  json_object('model_name', model_name))
FROM transcript_session_model_selections;
DROP TABLE transcript_session_model_selections;
