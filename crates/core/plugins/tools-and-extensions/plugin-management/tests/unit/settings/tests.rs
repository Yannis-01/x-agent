//! 启用状态的读取规则。

use super::*;

fn layers() -> EnabledLayers {
    EnabledLayers {
        user: [("solo@team".to_owned(), EnabledValue::Flag(true))]
            .into_iter()
            .collect(),
        project: [
            ("toolkit@team".to_owned(), EnabledValue::Flag(false)),
            ("solo@team".to_owned(), EnabledValue::Flag(false)),
        ]
        .into_iter()
        .collect(),
        local: [(
            "toolkit@team".to_owned(),
            EnabledValue::Versions(vec!["1.0.0".to_owned()]),
        )]
        .into_iter()
        .collect(),
    }
}

#[test]
fn the_most_specific_layer_decides_whether_a_plugin_is_enabled() {
    let layers = layers();

    // 项目本地的记录优先于项目级的记录。
    assert!(layers.is_enabled("toolkit@team"));
    // 项目级优先于用户级。
    assert!(!layers.is_enabled("solo@team"));
}

#[test]
fn a_plugin_without_any_record_is_enabled() {
    assert!(layers().is_enabled("unknown@team"));
    assert!(EnabledLayers::assume_enabled().is_enabled("toolkit@team"));
}

#[test]
fn version_constraints_count_as_enabled() {
    assert!(EnabledValue::Versions(Vec::new()).is_enabled());
    assert!(EnabledValue::Flag(true).is_enabled());
    assert!(!EnabledValue::Flag(false).is_enabled());
}

#[test]
fn removing_a_missing_record_does_not_clear_null_masks() {
    for field in [
        SettingsValue::Null,
        SettingsValue::from(serde_json::json!({"toolkit@team": null})),
    ] {
        assert!(
            enabled_edit(Some(&field), &[], "toolkit@team", None)
                .unwrap()
                .is_none()
        );
    }
}

#[test]
fn scopes_know_whether_they_can_be_installed_to() {
    for scope in [PluginScope::User, PluginScope::Project, PluginScope::Local] {
        assert!(scope.is_installable());
    }
    assert!(!PluginScope::Managed.is_installable());
    assert!(PluginScope::Project.belongs_to_project());
    assert!(PluginScope::Local.belongs_to_project());
    assert!(!PluginScope::User.belongs_to_project());
    assert!(!PluginScope::Managed.belongs_to_project());
    assert_eq!(PluginScope::parse("MANAGED"), Some(PluginScope::Managed));
}
