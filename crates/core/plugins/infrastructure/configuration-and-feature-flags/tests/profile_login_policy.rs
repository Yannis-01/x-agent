use codeagent_plugin_configuration_and_feature_flags::{
    ConfigError, PlatformLoginProfile, PlatformLoginProfileExt, PluginCatalog, Profile, ProfileExt,
};
use serde_json::json;

/// SDV for a persisted policy that can only be tightened by later input.
#[test]
fn sdv_login_policy_overlays_can_only_tighten_mode_and_provider_pin() {
    let active = Profile::from_yaml(
        "active",
        "security:\n  platform_login:\n    mode: required\n    expected_provider_id: fixture_1",
    )
    .unwrap();
    let catalog = PluginCatalog::new();
    let inherited = active
        .overlay(
            "candidate",
            "security:\n  platform_login:\n    mode: required",
            &catalog,
        )
        .unwrap();
    assert_eq!(
        serde_json::to_value(&inherited).unwrap()["security"]["platform_login"],
        json!({ "mode": "required", "expected_provider_id": "fixture_1" })
    );
    for (patch, field) in [
        ("mode: optional", "security.platform_login.mode"),
        (
            "expected_provider_id: null",
            "security.platform_login.expected_provider_id",
        ),
        (
            "expected_provider_id: other",
            "security.platform_login.expected_provider_id",
        ),
    ] {
        let yaml = format!("security:\n  platform_login:\n    {patch}");
        assert!(matches!(
            active.overlay("candidate", &yaml, &catalog),
            Err(ConfigError::WeakerSecurity { field: actual, .. }) if actual == field
        ));
    }
    let mut direct = active.security.platform_login.clone();
    assert!(
        direct
            .ensure_stricter(&PlatformLoginProfile::default(), "candidate")
            .is_ok()
    );
    direct.expected_provider_id = Some(String::from("other"));
    assert!(matches!(
        direct.ensure_stricter(&active.security.platform_login, "candidate"),
        Err(ConfigError::WeakerSecurity {
            field: "security.platform_login.expected_provider_id",
            ..
        })
    ));
}

/// SDV for the bound provider identifier format in direct startup configuration.
#[test]
fn sdv_startup_validates_provider_id_length_and_alphabet() {
    let mut profile = Profile::default();
    for invalid in ["", "Feishu", "a/b", "供应商", "a b", &"a".repeat(65)] {
        profile.security.platform_login.expected_provider_id = Some(invalid.into());
        assert!(matches!(
            profile.validate_startup("candidate"),
            Err(ConfigError::InvalidField {
                field: "security.platform_login.expected_provider_id",
                ..
            })
        ));
    }
    for valid in ["a", "a-1_b.c", &"a".repeat(64)] {
        profile.security.platform_login.expected_provider_id = Some(valid.into());
        assert!(profile.validate_startup("candidate").is_ok());
    }
}
