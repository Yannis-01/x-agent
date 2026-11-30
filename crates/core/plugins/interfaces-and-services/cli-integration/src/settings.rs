//! Workspace settings owned by this plugin.
use core_contracts::settings::*;

fn fields() -> Vec<FieldSpec> {
    vec![
        FieldSpec::string("theme"),
        FieldSpec::boolean("spinnerTipsEnabled"),
        FieldSpec::string("defaultShell"),
    ]
}

pub fn registration() -> Registration {
    Registration::new(crate::PLUGIN_ID, fields()).with_validator("cli/1", |source, values| {
        let errors = validate_registered_fields(&fields(), source, values);

        errors
    })
}
