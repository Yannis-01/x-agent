//! Workspace settings owned by this plugin.
use core_contracts::settings::*;

fn fields() -> &'static [FieldSpec] {
    static FIELDS: std::sync::LazyLock<Vec<FieldSpec>> =
        std::sync::LazyLock::new(|| declared_fields(include_str!("settings_fields.json")));
    &FIELDS
}

pub fn registration() -> Registration {
    Registration::new(crate::PLUGIN_ID, fields().iter().cloned())
        .with_compat(ReadCompat {
            rule_id: "model/2".into(),
            path_pairs: vec![
                ("modelAccess.defaultModel".into(), "model".into()),
                ("agent".into(), "default_agent".into()),
            ],
            convert,
        })
        .with_legacy_kind("agent", FieldType::String)
}

fn convert(
    source: ConfigSource,
    pairs: &[PathValues<'_>],
) -> Result<Vec<CompatEdit>, SettingsError> {
    let mut edits = Vec::new();
    for pair in pairs {
        let Some(old) = pair.old_value else { continue };
        let chosen = pair.new_value.unwrap_or(old);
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
