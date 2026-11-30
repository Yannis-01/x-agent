//! Workspace settings owned by this plugin.
use core_contracts::settings::*;

fn fields() -> &'static [FieldSpec] {
    static FIELDS: std::sync::LazyLock<Vec<FieldSpec>> = std::sync::LazyLock::new(|| {
        let mut fields = declared_fields(include_str!("settings_fields.json"));
        fields.push(FieldSpec::object("obs").properties([
            FieldSpec::string("host"),
            FieldSpec::integer("port").range(1., 65535.),
            FieldSpec::string("displayUrl"),
        ]));
        fields
    });
    &FIELDS
}

pub fn registration() -> Registration {
    Registration::new(crate::PLUGIN_ID, fields().iter().cloned())
}
