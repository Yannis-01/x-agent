//! Workspace settings owned by this plugin.
use core_contracts::settings::*;

fn fields() -> Vec<FieldSpec> {
    vec![
        FieldSpec::object("hooks").open(),
        FieldSpec::boolean("disableAllHooks"),
        FieldSpec::array("allowedHttpHookUrls"),
        FieldSpec::array("allowedChannelPlugins"),
        FieldSpec::boolean("channelsEnabled"),
    ]
}

pub fn registration() -> Registration {
    Registration::new(crate::PLUGIN_ID, fields()).with_validator("extension/1", |source, values| {
        let mut errors = validate_registered_fields(&fields(), source, values);
        if let Some(events) = values.get("hooks").and_then(|v| v.as_object()) {
            if events.values().any(|v| !v.is_null() && !v.is_array()) {
                errors.push(FieldDiagnostic {
                    source,
                    path: "hooks".into(),
                    message: "hook events must contain arrays".into(),
                });
            }
        }
        errors
    })
}
