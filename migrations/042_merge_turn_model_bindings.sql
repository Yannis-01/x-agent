CREATE TEMP TABLE turn_binding_migration_check (
    has_orphans INTEGER NOT NULL CHECK (has_orphans = 0)
);
INSERT INTO turn_binding_migration_check
SELECT EXISTS (
    SELECT 1
    FROM turn_model_bindings m
    LEFT JOIN turn_text_provider_bindings p USING (turn_id)
    WHERE p.turn_id IS NULL
);
DROP TABLE turn_binding_migration_check;

ALTER TABLE turn_text_provider_bindings
    ADD COLUMN provider_id TEXT CHECK (length(provider_id) > 0);
ALTER TABLE turn_text_provider_bindings
    ADD COLUMN model_id TEXT CHECK (
        (provider_id IS NULL) = (model_id IS NULL) AND
        (model_id IS NULL OR length(model_id) > 0)
    );
ALTER TABLE turn_text_provider_bindings ADD COLUMN model_name TEXT;
ALTER TABLE turn_text_provider_bindings
    ADD COLUMN selection_revision INTEGER CHECK (selection_revision > 0);
ALTER TABLE turn_text_provider_bindings ADD COLUMN selection_source TEXT;

UPDATE turn_text_provider_bindings AS binding
SET (provider_id, model_id, model_name, selection_revision, selection_source) = (
    SELECT model.provider_id, model.model_id, model.model_name,
           model.selection_revision, model.selection_source
    FROM turn_model_bindings AS model
    WHERE model.turn_id = binding.turn_id
)
WHERE binding.turn_id IN (SELECT turn_id FROM turn_model_bindings);

DROP TABLE turn_model_bindings;
