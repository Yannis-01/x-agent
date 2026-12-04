use codeagent_plugin_configuration_and_feature_flags::settings::validate_registered_fields;
use codeagent_plugin_configuration_and_feature_flags::settings::catalog::{
    FieldCatalog, SchemaKind, merge_layer,
};
use configuration_and_feature_flags_contracts::settings::*;
use serde_json::{Value, json};

fn doc(value: Value) -> Document {
    SettingsValue::from(value).as_object().unwrap().clone()
}

#[test]
fn explicitly_registered_any_supports_containers_and_schema_export() {
    let mut catalog = FieldCatalog::default();
    catalog
        .register(Registration::new(
            "owner",
            [FieldSpec::new("value", FieldType::Any)],
        ))
        .unwrap();
    let raw = doc(json!({"value":{"nested":[3,true],"apiKey":"private"}}));
    let layer = catalog.project(ConfigSource::Project, &raw);
    assert_eq!(layer.accepted, doc(json!({"value":{"nested":[3,true]}})));
    assert!(catalog.schema(SchemaKind::Effective)["properties"]["value"].is_object());
    assert!(catalog.schema(SchemaKind::Layer)["properties"]["value"].is_object());
}
fn mutation(value: Value) -> SettingsMutation {
    SettingsMutation::Patch(doc(value))
}
fn allow(_: Option<ConfigSource>, _: &Document) -> Vec<FieldDiagnostic> {
    vec![]
}
fn catalog() -> FieldCatalog {
    let mut c = FieldCatalog::default();
    c.register(
        Registration::new(
            "model",
            [
                FieldSpec::string("model"),
                FieldSpec::number("temperature").range(0., 2.),
            ],
        )
        .with_validator("model/1", |s, d| {
            validate_registered_fields(
                &[
                    FieldSpec::string("model"),
                    FieldSpec::number("temperature").range(0., 2.),
                ],
                s,
                d,
            )
        }),
    )
    .unwrap();
    let compat = ReadCompat {
        rule_id: "sandbox/v3".into(),
        path_pairs: vec![
            ("sandbox.active".into(), "sandboxEnabled".into()),
            ("sandbox.enabled".into(), "sandboxEnabled".into()),
        ],
        convert: |_, pairs| {
            let value = pairs[0]
                .new_value
                .or_else(|| pairs.iter().rev().find_map(|p| p.old_value))
                .unwrap();
            Ok(pairs
                .iter()
                .filter(|p| p.old_value.is_some())
                .map(|p| CompatEdit {
                    from: p.old_path.into(),
                    to: p.new_path.into(),
                    value: value.clone(),
                })
                .collect())
        },
    };
    c.register(
        Registration::new(
            "sandbox",
            [FieldSpec::object("sandbox").properties([
                FieldSpec::boolean("enabled").stored_at("sandboxEnabled"),
                FieldSpec::array("allow"),
            ])],
        )
        .with_compat(compat)
        .with_validator("sandbox/1", allow),
    )
    .unwrap();
    c
}
#[test]
fn registration_is_atomic_idempotent_and_checks_physical_and_historical_paths() {
    let mut c = catalog();
    let r = Registration::new("display", [FieldSpec::string("display")]);
    assert!(c.register(r.clone()).unwrap());
    assert!(!c.register(r).unwrap());
    for field in [
        FieldSpec::string("model"),
        FieldSpec::string("renamed").stored_at("sandboxEnabled"),
        FieldSpec::string("old").stored_at("sandbox.active"),
        FieldSpec::string("sandbox.child"),
    ] {
        let result = c.register(Registration::new(
            "other",
            [FieldSpec::string("newKey"), field],
        ));
        assert!(matches!(
            result,
            Err(SettingsError::FieldOwnershipConflict { .. })
        ));
        assert_eq!(c.owner_of("newKey"), None);
    }
}
#[test]
fn multiple_legacy_paths_preserve_explicit_new_values_and_unknown_siblings() {
    let c = catalog();
    let raw = doc(
        json!({"sandbox":{"enabled":true,"active":true,"future":9},"sandboxEnabled":false,"alien":4}),
    );
    let updated = c.migrate(ConfigSource::User, &raw).unwrap();
    assert_eq!(
        updated,
        doc(json!({"sandbox":{"future":9},"sandboxEnabled":false,"alien":4}))
    );
    assert_eq!(updated, c.migrate(ConfigSource::User, &updated).unwrap());
    let vis = c.project(ConfigSource::User, &updated);
    assert_eq!(vis.values, doc(json!({"sandbox":{"enabled":false}})));
    let bad = c.apply(
        WritableSource::User,
        &updated,
        &SettingsMutation::Edits(vec![SettingsEdit::Set {
            path: "sandbox".into(),
            value: json!({"enabled":true}).into(),
        }]),
        Some("sandbox"),
    );
    assert!(matches!(bad, Err(SettingsError::InvalidRequest(_))));
}
#[test]
fn patch_merge_set_remove_and_scope_preserve_the_other_storage_fields() {
    let c = catalog();
    let mut raw = doc(json!({"sandbox":{"allow":["a"],"future":7},"model":"x","alien":4}));
    raw = c
        .apply(
            WritableSource::Project,
            &raw,
            &mutation(json!({"sandbox":{"enabled":false,"allow":["a","b"]}})),
            Some("sandbox"),
        )
        .unwrap();
    assert_eq!(
        raw,
        doc(
            json!({"sandbox":{"allow":["a","b"],"future":7},"sandboxEnabled":false,"model":"x","alien":4})
        )
    );
    assert!(
        c.apply(
            WritableSource::User,
            &raw,
            &mutation(json!({"temperature":1})),
            Some("sandbox")
        )
        .is_err()
    );
    let edits = SettingsMutation::Edits(vec![
        SettingsEdit::Set {
            path: "sandbox.allow".into(),
            value: json!(["b"]).into(),
        },
        SettingsEdit::Remove {
            path: "sandbox.enabled".into(),
        },
    ]);
    raw = c
        .apply(WritableSource::User, &raw, &edits, Some("sandbox"))
        .unwrap();
    assert_eq!(
        raw,
        doc(json!({"sandbox":{"allow":["b"],"future":7},"model":"x","alien":4}))
    );
    assert!(
        c.apply(
            WritableSource::User,
            &raw,
            &mutation(json!({"sandbox":{"alien":1}})),
            None
        )
        .is_err()
    );
}
#[test]
fn projections_keep_invalid_direct_values_and_only_merge_accepted_fields() {
    let c = catalog();
    let raw = doc(json!({"model":"x","temperature":3,"alien":"private"}));
    let p = c.project(ConfigSource::Project, &raw);
    assert!(!p.invalid);
    assert_eq!(p.values, doc(json!({"model":"x","temperature":3})));
    assert_eq!(p.accepted, doc(json!({"model":"x"})));
    assert_eq!(p.diagnostics[0].source, Some(ConfigSource::Project));
    let f = c.project(ConfigSource::Flag, &raw);
    assert!(f.invalid);
    assert!(f.accepted.is_empty());
    assert!(
        c.validate_change(
            WritableSource::Project,
            &raw,
            &mutation(json!({"model":"y"}))
        )
        .is_ok()
    );
    assert!(matches!(
        c.validate_change(
            WritableSource::Project,
            &raw,
            &mutation(json!({"temperature":3}))
        ),
        Err(SettingsError::Validation(_))
    ));
    // The writer accepts structurally valid values without duplicating a business validator.
    assert!(
        c.apply(
            WritableSource::Project,
            &Document::new(),
            &mutation(json!({"temperature":3})),
            Some("model")
        )
        .is_ok()
    );
}
#[test]
fn mask_and_source_merge_preserve_distinct_missing_and_explicit_null() {
    let c = catalog();
    let raw = doc(json!({"sandbox":null}));
    assert!(c.migrate(ConfigSource::Project, &raw).is_err());
    assert_eq!(c.project(ConfigSource::Project, &raw).values, raw);
    let mut effective = doc(json!({"sandbox":{"enabled":true},"list":[1,2],"a":{"x":1}}));
    merge_layer(
        &mut effective,
        &doc(json!({"sandbox":null,"list":[2,3],"a":{"y":0}})),
    );
    assert_eq!(effective, doc(json!({"list":[1,2,3],"a":{"x":1,"y":0}})));
}
#[test]
fn private_values_and_redacted_extension_keys_are_not_sdk_editable() {
    let mut c = FieldCatalog::default();
    c.register(
        Registration::new(
            "env",
            [
                FieldSpec::object("env").open(),
                FieldSpec::string("token").private(),
            ],
        )
        .with_validator("env/1", allow)
        .with_public_projection("safe/1", |d| {
            if let Some(e) = d.get_mut("env").and_then(SettingsValue::as_object_mut) {
                e.remove("SECRET");
            }
        }),
    )
    .unwrap();
    let original = doc(json!({"token":"s","env":{"LANG":"en","SECRET":"s"}}));
    assert_eq!(
        c.project(ConfigSource::User, &original).values,
        doc(json!({"env":{"LANG":"en"}}))
    );
    assert!(
        c.validate_change(
            WritableSource::User,
            &original,
            &mutation(json!({"env":{"LANG":"fr"}}))
        )
        .is_ok()
    );
    for patch in [json!({"env":{"SECRET":null}}), json!({"token":null})] {
        assert!(
            c.validate_change(WritableSource::User, &original, &mutation(patch))
                .is_err()
        );
    }
}
#[test]
fn schemas_use_logical_and_physical_paths() {
    let c = catalog();
    let file = c.schema(SchemaKind::Layer);
    let effective = c.schema(SchemaKind::Effective);
    assert!(file["properties"]["sandboxEnabled"].is_object());
    assert_eq!(
        effective["properties"]["sandbox"]["properties"]["enabled"]["type"],
        "boolean"
    );
}
#[test]
fn replacements_keep_private_siblings_and_do_not_address_a_field_by_legacy_alias() {
    let c = catalog();
    let raw = doc(json!({"sandbox":{"future":7}}));
    assert!(
        c.apply(
            WritableSource::Project,
            &raw,
            &mutation(json!({"sandbox":42})),
            None
        )
        .is_err()
    );
    let mut c = FieldCatalog::default();
    c.register(
        Registration::new(
            "plug",
            [FieldSpec::object("flags")
                .open()
                .properties([FieldSpec::boolean("visible").stored_at("flatVisible")])],
        )
        .with_compat(ReadCompat {
            path_pairs: vec![("flags.legacy".into(), "flatVisible".into())],
            rule_id: "1".into(),
            convert: |_, _| Ok(vec![]),
        }),
    )
    .unwrap();
    for change in [
        SettingsMutation::Edits(vec![SettingsEdit::Set {
            path: "flags.legacy".into(),
            value: json!(true).into(),
        }]),
        SettingsMutation::Edits(vec![SettingsEdit::Set {
            path: "flags".into(),
            value: json!({"legacy":true}).into(),
        }]),
        SettingsMutation::Edits(vec![SettingsEdit::Remove {
            path: "flags.legacy".into(),
        }]),
        mutation(json!({"flags":{"legacy":true}})),
    ] {
        assert!(
            c.apply(WritableSource::Project, &Document::new(), &change, None)
                .is_err()
        );
    }
}

#[test]
fn defaults_and_whole_object_replacement_translate_nested_logical_names() {
    let mut c = FieldCatalog::default();
    c.register(Registration::new(
        "plug",
        [FieldSpec::object("flags")
            .properties([FieldSpec::boolean("sub.group.visible").stored_at("flatVisible")])
            .default_value(json!({"sub":{"group":{"visible":true}}}))],
    ))
    .unwrap();
    assert_eq!(c.defaults(), doc(json!({"flatVisible":true})));
    let change = SettingsMutation::Edits(vec![SettingsEdit::Set {
        path: "flags".into(),
        value: json!({"sub":{"group":{"visible":false}}}).into(),
    }]);
    assert_eq!(
        c.apply(WritableSource::Project, &c.defaults(), &change, None)
            .unwrap(),
        doc(json!({"flatVisible":false}))
    );
}

#[test]
fn numeric_array_deduplication_uses_the_same_identity_as_the_hash() {
    let mut current: Document = serde_json::from_str(r#"{"items":[1.0,{"k":1e0}]}"#).unwrap();
    let incoming: Document = serde_json::from_str(r#"{"items":[1,{"k":1.00},2]}"#).unwrap();
    merge_layer(&mut current, &incoming);
    assert_eq!(current["items"].as_array().unwrap().len(), 3);
}
#[test]
fn sdk_public_project_patch_preserves_hidden_fields_at_all_depths() {
    let mut c = FieldCatalog::default();
    c.register(
        Registration::new("session", [FieldSpec::object("projects").open()])
            .with_validator("session/1", allow)
            .with_public_projection("session/public", |d| {
                if let Some(projects) = d.get_mut("projects").and_then(SettingsValue::as_object_mut)
                {
                    for info in projects
                        .values_mut()
                        .filter_map(SettingsValue::as_object_mut)
                    {
                        info.retain(|k, _| k == "allowed");
                    }
                }
            }),
    )
    .unwrap();
    let raw = doc(json!({"projects":{"/work/a.b":{"allowed":["a"],"lastPrivateSession":"id"}}}));
    let patch = mutation(json!({"projects":{"/work/a.b":{"allowed":["b"]}}}));
    c.validate_change(WritableSource::User, &raw, &patch)
        .unwrap();
    let saved = c.apply(WritableSource::User, &raw, &patch, None).unwrap();
    assert_eq!(saved["projects"]["/work/a.b"]["lastPrivateSession"], "id");
    for patch in [
        json!({"projects":null}),
        json!({"projects":{"/work/a.b":null}}),
        json!({"projects":{"/work/a.b":{"lastPrivateSession":"rewrite"}}}),
    ] {
        assert!(
            c.validate_change(WritableSource::User, &raw, &mutation(patch))
                .is_err()
        );
    }
}

#[test]
fn missing_validators_and_undeclared_composite_data_fail_closed() {
    let mut c = catalog();
    c.register(Registration::new("display", [FieldSpec::string("display")]).without_validator())
        .unwrap();
    let raw = doc(json!({"display":"blue","model":{"unknownPrivateProperty":"sensitive"}}));
    let view = c.project(ConfigSource::User, &raw);
    assert_eq!(view.values, doc(json!({"display":"blue"})));
    assert!(view.accepted.is_empty());
    assert_eq!(view.diagnostics.len(), 2);
    assert!(
        c.validate_change(
            WritableSource::User,
            &raw,
            &mutation(json!({"display":"red"}))
        )
        .is_err()
    );
}
#[test]
fn simple_declarations_supply_the_default_owner_validator() {
    let mut c = FieldCatalog::default();
    c.register(Registration::new("display", [FieldSpec::string("display")]))
        .unwrap();
    let valid = doc(json!({"display":"blue"}));
    assert_eq!(c.project(ConfigSource::User, &valid).accepted, valid);
    assert!(
        c.validate_change(
            WritableSource::User,
            &valid,
            &mutation(json!({"display":42}))
        )
        .is_err()
    );
}

#[test]
fn repairing_a_malformed_parent_preserves_independently_stored_and_legacy_children() {
    let mut catalog = FieldCatalog::default();
    let mut details = declared_fields(
        r#"{"details":{"type":"object","additionalProperties":{
        "type":"object","properties":{"label":{"type":"string"},"note":{"writeOnly":true}}
    }}}"#,
    )
    .remove(0);
    details.stored_at = Some("separateDetails".into());
    catalog
        .register(
            Registration::new(
                "test.detached",
                [FieldSpec::object("options").properties([
                    FieldSpec::boolean("enabled"),
                    FieldSpec::string("note").private().stored_at("savedNote"),
                    details,
                ])],
            )
            .with_compat(ReadCompat {
                rule_id: "v2".into(),
                path_pairs: vec![
                    ("oldNote".into(), "savedNote".into()),
                    ("oldDetails".into(), "separateDetails".into()),
                ],
                convert: |_, _| Ok(vec![]),
            }),
        )
        .unwrap();
    for original in [
        json!({"savedNote":"keep"}),
        json!({"options":42,"savedNote":"keep"}),
        json!({"options":42,"oldNote":"keep"}),
        json!({"options":42,"oldNote":"older","savedNote":"keep"}),
        json!({"options":42,"separateDetails":{"item":{"label":"x","note":"keep","future":"keep"}}}),
        json!({"options":42,"separateDetails":{"item":{"label":"current"}},"oldDetails":{"item":{"note":"hidden","label":"old"}}}),
    ] {
        let original = doc(original);
        let fix = mutation(json!({"options":{"enabled":true}}));
        catalog
            .validate_change(WritableSource::User, &original, &fix)
            .unwrap();
        let saved = catalog
            .apply(WritableSource::User, &original, &fix, None)
            .unwrap();
        let mut expected = original.clone();
        expected.insert("options".into(), json!({"enabled":true}).into());
        assert_eq!(saved, expected);
        assert!(
            catalog
                .validate_change(
                    WritableSource::User,
                    &original,
                    &mutation(json!({"options":null}))
                )
                .is_err()
        );
    }
}

#[test]
fn shadowed_members_of_open_objects_and_explicit_null_private_slots_are_preserved() {
    let mut catalog = FieldCatalog::default();
    let mut fields = declared_fields(r#"{"slots":{"type":"array","items":{"writeOnly":true}}}"#);
    fields.push(FieldSpec::object("options").open().properties([
        FieldSpec::boolean("enabled").stored_at("flatEnabled"),
        FieldSpec::string("label").stored_at("options.enabled.label"),
    ]));
    catalog
        .register(Registration::new("test.shadow", fields))
        .unwrap();
    let original = doc(json!({"options":{"enabled":"future"},"slots":[null]}));
    let public = catalog.project(ConfigSource::User, &original).values;
    assert_eq!(public["options"], json!({}));
    assert_eq!(public["slots"], json!([null]));
    let fix = mutation(json!({"options":{"enabled":true}}));
    catalog
        .validate_change(WritableSource::User, &original, &fix)
        .unwrap();
    let saved = catalog
        .apply(WritableSource::User, &original, &fix, None)
        .unwrap();
    assert_eq!(saved["options"]["enabled"], "future");
    assert_eq!(saved["flatEnabled"], true);
    let shared_parent = doc(json!({"options":{"enabled":{"label":"old","future":"keep"}}}));
    let change = mutation(json!({"options":{"label":"updated"}}));
    catalog
        .validate_change(WritableSource::User, &shared_parent, &change)
        .unwrap();
    let saved = catalog
        .apply(WritableSource::User, &shared_parent, &change, None)
        .unwrap();
    assert_eq!(
        saved["options"]["enabled"],
        json!({"label":"updated","future":"keep"})
    );
    for change in [
        mutation(json!({"options":null})),
        mutation(json!({"slots":null})),
    ] {
        assert!(
            catalog
                .validate_change(WritableSource::User, &original, &change)
                .is_err()
        );
    }
}
