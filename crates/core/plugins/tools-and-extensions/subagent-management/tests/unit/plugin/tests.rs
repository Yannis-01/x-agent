//! Compatibility setting declarations contributed by the subagent plugin.

use super::*;

/// UT for the compatibility field declaration.
///
/// # Brief
/// - Build the subagent plugin declaration.
/// - Verify the shared owner, user-only scope, and absence of injected defaults.
#[test]
fn ut_compatibility_fields_are_user_only_without_defaults() {
    let registration = compatibility_field_registration();
    assert_eq!(registration.owner, "compatibility_assets");
    let fields = registration
        .fields
        .iter()
        .map(|field| {
            (
                field.path.as_str(),
                field.writable.as_deref(),
                field.default.as_ref(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        fields,
        [
            ("opencodeCompat", Some(&[WritableSource::User][..]), None),
            ("claudeCompat", Some(&[WritableSource::User][..]), None),
            ("agentsCompat", Some(&[WritableSource::User][..]), None),
        ]
    );
}
