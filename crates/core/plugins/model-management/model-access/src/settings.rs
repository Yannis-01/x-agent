//! Workspace settings owned by this plugin.
use core_contracts::settings::*;

fn fields() -> Vec<FieldSpec> {
    vec![
        FieldSpec::string("model"),
        FieldSpec::string("provider"),
        FieldSpec::string("advisorModel"),
        FieldSpec::string("agent"),
        FieldSpec::string("effortLevel"),
        FieldSpec::number("temperature")
            .range(0., 2.)
            .default_value(0.5),
        FieldSpec::number("topP").range(0., 1.),
        FieldSpec::number("frequencyPenalty").range(-2., 2.),
        FieldSpec::number("presencePenalty").range(-2., 2.),
        FieldSpec::boolean("alwaysThinkingEnabled"),
        FieldSpec::boolean("disableSubagentThinking"),
        FieldSpec::boolean("passthroughMetadata"),
        FieldSpec::boolean("stripEnableThinkingForCustomModel"),
        FieldSpec::boolean("fastMode"),
        FieldSpec::boolean("fastModePerSessionOptIn"),
    ]
}

pub fn registration() -> Registration {
    Registration::new(crate::PLUGIN_ID, fields())
        .with_validator("model/1", |source, values| {
            let mut errors = validate_registered_fields(&fields(), source, values);
            if values
                .get("effortLevel")
                .and_then(|v| v.as_str())
                .is_some_and(|s| !matches!(s, "low" | "medium" | "high" | "max"))
            {
                errors.push(FieldDiagnostic {
                    source,
                    path: "effortLevel".into(),
                    message: "expected low, medium, high or max".into(),
                });
            }
            errors
        })
        .with_compat(ReadCompat {
            rule_id: "model/1".into(),
            path_pairs: vec![("modelAccess.defaultModel".into(), "model".into())],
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
        if !chosen.is_null() && !chosen.is_string() {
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
                expected: "string".into(),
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
