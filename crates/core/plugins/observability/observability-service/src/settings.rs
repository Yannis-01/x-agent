//! Workspace settings owned by this plugin.
use core_contracts::settings::*;

fn fields() -> Vec<FieldSpec> {
    vec![FieldSpec::object("obs").properties([
        FieldSpec::string("host"),
        FieldSpec::integer("port").range(1., 65535.),
        FieldSpec::string("displayUrl"),
    ])]
}

pub fn registration() -> Registration {
    Registration::new(crate::PLUGIN_ID, fields()).with_validator(
        "observability/1",
        |source, values| {
            let errors = validate_registered_fields(&fields(), source, values);

            errors
        },
    )
}
