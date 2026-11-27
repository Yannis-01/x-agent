use codeagent_plugin_configuration_and_feature_flags::{
    ConfigError, ConfigManager, PluginCatalog, PluginField, PluginSchema, SettingKind, UpdatePolicy,
};
use std::collections::{BTreeMap, BTreeSet};

fn catalog() -> PluginCatalog {
    BTreeMap::from([
        (
            "model_provider".into(),
            PluginSchema {
                implementation: "builtin.default".into(),
                replacements: BTreeSet::from(["builtin.alternate".into()]),
                enabled_by_default: true,
                required: false,
                fields: BTreeMap::from([
                    (
                        "output_limit".into(),
                        PluginField {
                            kind: SettingKind::PositiveInteger,
                            update: UpdatePolicy::HotUpdate,
                        },
                    ),
                    (
                        "provider_key".into(),
                        PluginField {
                            kind: SettingKind::SecretReference,
                            update: UpdatePolicy::FiberUpdate,
                        },
                    ),
                ]),
            },
        ),
        (
            "filesystem_tool".into(),
            PluginSchema {
                implementation: "builtin.filesystem".into(),
                replacements: BTreeSet::new(),
                enabled_by_default: true,
                required: true,
                fields: BTreeMap::new(),
            },
        ),
    ])
}

#[test]
fn plugin_settings_use_only_the_host_registered_schema() {
    let mut manager = ConfigManager::with_plugins(catalog()).unwrap();
    for yaml in [
        "plugins:\n  unknown:\n    enabled: true",
        "plugins:\n  model_provider:\n    config:\n      undeclared: 20",
        "plugins:\n  model_provider:\n    config:\n      output_limit: 0",
        "plugins:\n  model_provider:\n    config:\n      output_limit: '20'",
        "plugins:\n  filesystem_tool:\n    enabled: false",
        "plugins:\n  filesystem_tool:\n    implementation: builtin.alternate",
        "plugins:\n  filesystem_tool:\n    replace_policy: allowlisted",
    ] {
        assert!(
            manager
                .apply("plugins.yaml", yaml, UpdatePolicy::EraReplace)
                .is_err(),
            "{yaml}"
        );
    }
    let change = manager.apply(
        "plugins.yaml",
        "plugins:\n  model_provider:\n    enabled: true\n    implementation: builtin.default\n    config: {}\n  filesystem_tool:\n    enabled: true\n    implementation: builtin.filesystem\n    replace_policy: fixed",
        UpdatePolicy::HotUpdate,
    ).unwrap();
    assert!(change.fields.is_empty());
    assert!(change.snapshot.profile.plugins["filesystem_tool"].enabled);
}

#[test]
fn plugin_update_and_rollback_follow_field_level_rules() {
    let mut manager = ConfigManager::with_plugins(catalog()).unwrap();
    let initial = manager.current();
    let change = manager
        .apply(
            "plugins.yaml",
            "plugins:\n  model_provider:\n    config:\n      output_limit: 512",
            UpdatePolicy::HotUpdate,
        )
        .unwrap();
    assert_eq!(
        change.fields[0].path,
        "plugins.model_provider.config.output_limit"
    );
    assert_eq!(change.fields[0].policy, UpdatePolicy::HotUpdate);
    assert!(initial.profile.plugins["model_provider"].config.is_empty());
    let rolled_back = manager.rollback(UpdatePolicy::HotUpdate).unwrap();
    assert!(
        rolled_back.snapshot.profile.plugins["model_provider"]
            .config
            .is_empty()
    );

    let yaml = "plugins:\n  model_provider:\n    implementation: builtin.alternate";
    assert!(matches!(
        manager.apply("plugins.yaml", yaml, UpdatePolicy::HotUpdate),
        Err(ConfigError::UpdateRequires { .. })
    ));
    assert!(
        manager
            .apply("plugins.yaml", yaml, UpdatePolicy::EraReplace)
            .is_ok()
    );
}

#[test]
fn secret_values_have_to_be_versioned_references() {
    let mut manager = ConfigManager::with_plugins(catalog()).unwrap();
    let yaml = "plugins:\n  model_provider:\n    config:\n      provider_key: secret-plaintext";
    let error = manager
        .apply("plugins.yaml", yaml, UpdatePolicy::EraReplace)
        .unwrap_err();
    assert!(!error.to_string().contains("secret-plaintext"));
    let yaml = "plugins:\n  model_provider:\n    config:\n      provider_key: { name: provider-key, version: v2 }";
    assert!(matches!(
        manager.apply("plugins.yaml", yaml, UpdatePolicy::HotUpdate),
        Err(ConfigError::UpdateRequires { .. })
    ));
    let change = manager
        .apply("plugins.yaml", yaml, UpdatePolicy::FiberUpdate)
        .unwrap();
    assert_eq!(
        change.fields[0].path,
        "plugins.model_provider.config.provider_key"
    );
    assert_eq!(change.fields[0].new_digest.len(), 64);
}
