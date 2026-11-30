use codeagent_plugin_configuration_and_feature_flags::settings::catalog::{
    FieldCatalog, SchemaKind,
};
use core_contracts::settings::{ConfigSource, Document, SettingsMutation, WritableSource};
use serde_json::{Value, json};

fn catalog() -> FieldCatalog {
    let mut catalog = FieldCatalog::default();
    for owner in core_bootstrap::builtin_settings_registrations() {
        catalog.register(owner).unwrap();
    }
    catalog
}

#[test]
fn removing_an_absent_map_member_keeps_an_empty_target_absent() {
    let catalog = catalog();
    let change = SettingsMutation::Patch(document(json!({"modelOverrides":{"gone":null}})));
    assert_eq!(
        catalog
            .apply(WritableSource::Project, &Document::new(), &change, None)
            .unwrap(),
        Document::new()
    );
}

#[test]
fn removing_an_absent_union_object_member_preserves_the_inherited_boolean() {
    let catalog = catalog();
    let change = SettingsMutation::Patch(document(json!({"formatter":{"ghost":null}})));
    for original in [Document::new(), document(json!({"formatter":false}))] {
        let updated = catalog
            .apply(WritableSource::Project, &original, &change, None)
            .unwrap();
        assert_eq!(original, updated);
    }
}

#[test]
fn moved_model_leaf_still_obeys_a_mask_on_its_historical_parent() {
    let catalog = catalog();
    for (project, expected) in [
        (json!({"modelAccess":null}), None),
        (json!({"modelAccess":null,"model":"custom"}), Some("custom")),
    ] {
        let raw = document(project);
        assert!(catalog.migrate(ConfigSource::Project, &raw).is_err());
        let layer = catalog.project(ConfigSource::Project, &raw);
        let mut merged = document(json!({"model":"inherited"}));
        codeagent_plugin_configuration_and_feature_flags::settings::catalog::merge_layer(
            &mut merged,
            &layer.accepted,
        );
        assert_eq!(merged.get("model").and_then(Value::as_str), expected);
    }
}

fn document(value: Value) -> Document {
    value.as_object().unwrap().clone()
}

#[test]
fn sdk_field_shapes_and_file_schema_share_the_builtin_owners() {
    let catalog = catalog();
    let schema = catalog.schema(SchemaKind::Effective);
    assert_eq!(
        schema["properties"]["agent"]["additionalProperties"]["properties"]["model"]["type"],
        "string"
    );
    assert_eq!(schema["properties"]["respectGitignore"]["default"], true);
    assert_eq!(schema["properties"]["cleanupPeriodDays"]["default"], 30);
    assert!(
        schema["properties"]["enterprise"]["properties"]
            .get("apiKey")
            .is_none()
    );
    let layer = catalog.schema(SchemaKind::Layer);
    assert!(layer["properties"].get("sandboxEnabled").is_some());
    assert!(
        layer["properties"]["sandbox"]["properties"]
            .get("enabled")
            .is_none()
    );

    for value in [
        json!({"respectGitignore":false,"agent":{"team.review":{"model":"a","mode":"subagent"}}}),
        json!({"mcpServers":{"a.b":{"type":"stdio","command":"tool","args":["a"]}}}),
        json!({"formatter":false,"defaultShell":"powershell","autoupdate":"notify"}),
        json!({"permissions":{"allow":["Read(*.rs)"],"defaultMode":"acceptEdits"}}),
        json!({"allowedChannelPlugins":[{"marketplace":"local","plugin":"notify"}]}),
    ] {
        let patch = SettingsMutation::Patch(document(value.clone()));
        catalog
            .validate_change(WritableSource::Project, &Document::new(), &patch)
            .unwrap();
        let raw = catalog
            .apply(WritableSource::Project, &Document::new(), &patch, None)
            .unwrap();
        assert_eq!(
            catalog.project(ConfigSource::Project, &raw).accepted,
            document(value)
        );
    }
    for value in [
        json!({"agent":"team"}),
        json!({"agent":{"review":{"mode":"bad"}}}),
        json!({"defaultShell":"invalid"}),
        json!({"permissions":{"defaultMode":"invalid"}}),
        json!({"permissions":{"allow":["Read("]}}),
        json!({"allowedHttpHookUrls":[false]}),
        json!({"allowedChannelPlugins":[{"plugin":"missing-marketplace"}]}),
        json!({"mcpServers":{"bad":{"type":"http","url":33}}}),
    ] {
        let patch = SettingsMutation::Patch(document(value.clone()));
        assert!(
            catalog
                .validate_change(WritableSource::Project, &Document::new(), &patch)
                .is_err(),
            "{value}"
        );
    }
}

#[test]
fn sdk_projection_and_edits_protect_private_data_inside_dynamic_records() {
    let catalog = catalog();
    let raw = document(json!({
        "futureTop":"hidden",
        "agent":{"team.review":{"model":"a","unknownPrivate":"hidden","options":{"apiKey":"hidden","color":"red"}}},
        "mcpServers":{"tool":{"type":"stdio","command":"service","env":{"SECRET":"hidden"}}},
        "enterprise":{"apiKey":"hidden","mainModel":"a"}
    }));
    let visible = catalog.project(ConfigSource::User, &raw);
    assert!(
        !serde_json::to_string(&visible.values)
            .unwrap()
            .contains("hidden")
    );
    assert_eq!(
        visible.values["agent"]["team.review"]["options"]["color"],
        "red"
    );
    for edit in [
        json!({"agent":{"team.review":{"model":"b"}}}),
        json!({"mcpServers":{"tool":{"args":["new"]}}}),
    ] {
        let patch = SettingsMutation::Patch(document(edit));
        catalog
            .validate_change(WritableSource::User, &raw, &patch)
            .unwrap();
        let new = catalog
            .apply(WritableSource::User, &raw, &patch, None)
            .unwrap();
        assert_eq!(
            new["mcpServers"]["tool"]["env"],
            raw["mcpServers"]["tool"]["env"]
        );
        assert_eq!(new["agent"]["team.review"]["unknownPrivate"], "hidden");
    }
    for edit in [
        json!({"agent":{"team.review":{"options":{"apiKey":"changed"}}}}),
        json!({"mcpServers":{"tool":{"env":null}}}),
        json!({"enterprise":{"apiKey":"changed"}}),
    ] {
        assert!(
            catalog
                .validate_change(
                    WritableSource::User,
                    &raw,
                    &SettingsMutation::Patch(document(edit))
                )
                .is_err()
        );
    }
}

#[test]
fn migrating_string_agent_separates_default_selection_from_agent_definitions() {
    let catalog = catalog();
    let legacy =
        document(json!({"agent":"review","modelAccess":{"defaultModel":"small"},"future":7}));
    assert_eq!(
        catalog.migrate(ConfigSource::User, &legacy).unwrap(),
        document(json!({"default_agent":"review","model":"small","future":7}))
    );
    let explicit = document(json!({"agent":"old","default_agent":null}));
    assert_eq!(
        catalog.migrate(ConfigSource::User, &explicit).unwrap(),
        document(json!({"default_agent":null}))
    );
    let modern = document(json!({"agent":{"review":{"model":"small"}},"default_agent":"review"}));
    assert_eq!(
        catalog.migrate(ConfigSource::User, &modern).unwrap(),
        modern
    );
    let patch = SettingsMutation::Patch(document(json!({"default_agent":null})));
    let remaining = catalog
        .apply(WritableSource::User, &modern, &patch, None)
        .unwrap();
    assert_eq!(
        remaining,
        document(json!({"agent":{"review":{"model":"small"}}}))
    );
    assert!(
        catalog
            .validate_change(
                WritableSource::User,
                &modern,
                &SettingsMutation::Patch(document(json!({"agent":"new"})))
            )
            .is_err()
    );
}
