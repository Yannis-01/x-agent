//! Workspace settings owned by this plugin.
use core_contracts::settings::*;

fn fields() -> Vec<FieldSpec> {
    vec![
        FieldSpec::object("permissions").properties([
            FieldSpec::array("allow"),
            FieldSpec::array("deny"),
            FieldSpec::array("ask"),
            FieldSpec::string("defaultMode"),
            FieldSpec::string("disableBypassPermissionsMode"),
            FieldSpec::array("additionalDirectories"),
        ]),
        FieldSpec::integer("permissionWaitTimeoutMs").range(0., i64::MAX as f64),
    ]
}

pub fn registration() -> Registration {
    Registration::new(crate::PLUGIN_ID, fields()).with_validator(
        "permission/1",
        |source, values| {
            let mut errors = validate_registered_fields(&fields(), source, values);
            if let Some(rules) = values.get("permissions").and_then(|p| p.as_object()) {
                for name in ["allow", "deny", "ask", "additionalDirectories"] {
                    if rules
                        .get(name)
                        .and_then(|r| r.as_array())
                        .is_some_and(|items| {
                            items
                                .iter()
                                .any(|v| v.as_str().is_none_or(|s| s.trim().is_empty()))
                        })
                    {
                        errors.push(FieldDiagnostic {
                            source,
                            path: format!("permissions.{name}"),
                            message: "expected a list of non-empty strings".into(),
                        });
                    }
                }
            }
            errors
        },
    )
}
