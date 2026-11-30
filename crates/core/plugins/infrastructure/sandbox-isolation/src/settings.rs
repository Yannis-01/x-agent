//! Workspace settings owned by this plugin.
use core_contracts::settings::*;

fn fields() -> Vec<FieldSpec> {
    vec![
        FieldSpec::object("sandbox")
            .properties([FieldSpec::boolean("enabled").stored_at("sandboxEnabled")]),
    ]
}

pub fn registration() -> Registration {
    Registration::new(crate::PLUGIN_ID, fields())
        .with_validator("sandbox/1", |source, values| {
            let errors = validate_registered_fields(&fields(), source, values);

            errors
        })
        .with_compat(ReadCompat {
            rule_id: "sandbox/1".into(),
            path_pairs: vec![
                ("sandbox.active".into(), "sandboxEnabled".into()),
                ("sandbox.enabled".into(), "sandboxEnabled".into()),
            ],
            convert,
        })
}

fn convert(
    source: ConfigSource,
    pairs: &[PathValues<'_>],
) -> Result<Vec<CompatEdit>, SettingsError> {
    // A current value (including an explicit null) wins, followed by the newest legacy spelling.
    let Some(chosen) = pairs
        .iter()
        .find_map(|p| p.new_value)
        .or_else(|| pairs.iter().rev().find_map(|p| p.old_value))
    else {
        return Ok(vec![]);
    };
    let mut edits = Vec::new();
    for pair in pairs.iter().filter(|p| p.old_value.is_some()) {
        if !chosen.is_null() && !chosen.is_boolean() {
            let actual = if chosen.is_object() {
                "object"
            } else if chosen.is_array() {
                "array"
            } else if chosen.is_number() {
                "number"
            } else if chosen.is_string() {
                "string"
            } else {
                "boolean"
            };
            return Err(SettingsError::InvalidMigrationValue {
                source,
                owner: crate::PLUGIN_ID.into(),
                from: pair.old_path.into(),
                to: pair.new_path.into(),
                expected: "boolean".into(),
                actual_type: actual.into(),
            });
        }
        edits.push(CompatEdit {
            from: pair.old_path.into(),
            to: pair.new_path.into(),
            value: chosen.clone(),
        });
    }
    Ok(edits)
}
