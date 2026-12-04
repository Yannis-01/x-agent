use codeagent_plugin_configuration_and_feature_flags::settings::validate_registered_fields;
use codeagent_plugin_configuration_and_feature_flags::settings::catalog::{
    FieldCatalog, SchemaKind, merge_layer,
};
use configuration_and_feature_flags_contracts::settings::{
    CompatEdit, ConfigSource, Document, FieldSpec, FieldType, ReadCompat, Registration,
    SettingsEdit, SettingsError, SettingsMutation, SettingsValue, WritableSource, declared_fields,
};
use serde_json::{Value, json};

fn document(value: Value) -> Document {
    SettingsValue::from(value).as_object().unwrap().clone()
}

fn patch(value: Value) -> SettingsMutation {
    SettingsMutation::Patch(document(value))
}

#[test]
fn declared_numeric_bounds_and_enums_agree_with_exported_schema() {
    let fields = declared_fields(
        r#"{
        "quota": {"type":"integer","maximum":9007199254740993,"default":9007199254740993},
        "choice": {"enum":[1,{"nested":[-0.00,1e1000000000000000000000000000000000000000001]}]},
        "tiny": {"type":"array","items":{"type":"number","minimum":0.123456789012345678901}}
    }"#,
    );
    for input in [
        r#"{"quota":9007199254740993,"choice":1.0,"tiny":[0.123456789012345678901]}"#,
        r#"{"choice":1e0}"#,
        r#"{"choice":{"nested":[0,10e1000000000000000000000000000000000000000000]}}"#,
    ] {
        let values: Document = serde_json::from_str(input).unwrap();
        assert!(
            validate_registered_fields(&fields, None, &values).is_empty(),
            "{input}"
        );
    }
    for input in [
        r#"{"quota":9007199254740994}"#,
        r#"{"tiny":[0.1234567890123456789009]}"#,
        r#"{"choice":{"nested":[0,1e1000000000000000000000000000000000000000000]}}"#,
    ] {
        let values: Document = serde_json::from_str(input).unwrap();
        assert!(
            !validate_registered_fields(&fields, None, &values).is_empty(),
            "{input}"
        );
    }
    let mut catalog = FieldCatalog::default();
    catalog.register(Registration::new("test", fields)).unwrap();
    let schema = catalog.schema(SchemaKind::Effective);
    let properties = &schema["properties"];
    assert_eq!(
        properties["quota"]["maximum"].to_string(),
        "9007199254740993"
    );
    assert_eq!(
        properties["quota"]["default"].to_string(),
        "9007199254740993"
    );
    assert_eq!(
        properties["tiny"]["items"]["minimum"].to_string(),
        "0.123456789012345678901"
    );
    for invalid in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let invalid = FieldSpec::number("bad").range(invalid, 10.0);
        assert!(
            catalog
                .register(Registration::new("invalid", [invalid]))
                .is_err()
        );
    }
}

fn catalog() -> FieldCatalog {
    let mut fields = declared_fields(
        r#"{
            "entries": {
                "type": "object",
                "additionalProperties": {
                    "type": "object",
                    "properties": {
                        "label": {"type":"string"},
                        "internal": {"type":"string","writeOnly":true},
                        "options": {"type":"object","additionalProperties":{}}
                    }
                }
            },
            "display": {"anyOf":[{"type":"boolean"},{"type":"object","additionalProperties":{"type":"string"}}]}
        }"#,
    );
    fields.push(FieldSpec::string("selection"));
    fields.push(
        FieldSpec::string("caption")
            .stored_at("storedCaption")
            .default_value("default"),
    );
    let registration = Registration::new("test.catalog", fields)
        .with_compat(ReadCompat {
            rule_id: "test.catalog/1".into(),
            path_pairs: vec![
                ("legacy.caption".into(), "storedCaption".into()),
                ("entries".into(), "selection".into()),
            ],
            convert: |_, pairs| {
                Ok(pairs
                    .iter()
                    .filter_map(|pair| {
                        let old = pair.old_value?;
                        Some(CompatEdit {
                            from: pair.old_path.into(),
                            to: pair.new_path.into(),
                            value: pair.new_value.unwrap_or(old).clone(),
                        })
                    })
                    .collect())
            },
        })
        .with_legacy_kind("entries", FieldType::String);
    let mut catalog = FieldCatalog::default();
    catalog.register(registration).unwrap();
    catalog
}

#[test]
fn removing_an_absent_map_or_union_member_leaves_the_original_value() {
    let catalog = catalog();
    for (original, change) in [
        (json!({}), json!({"entries":{"missing":null}})),
        (json!({}), json!({"display":{"missing":null}})),
        (
            json!({"display":false}),
            json!({"display":{"missing":null}}),
        ),
    ] {
        let original = document(original);
        assert_eq!(
            catalog
                .apply(WritableSource::Project, &original, &patch(change), None)
                .unwrap(),
            original
        );
    }
}

#[test]
fn a_moved_leaf_obeys_a_mask_on_its_historical_parent() {
    let catalog = catalog();
    for (raw, expected) in [
        (json!({"legacy":null}), None),
        (
            json!({"legacy":null,"storedCaption":"custom"}),
            Some("custom"),
        ),
    ] {
        let raw = document(raw);
        assert!(catalog.migrate(ConfigSource::Project, &raw).is_err());
        let layer = catalog.project(ConfigSource::Project, &raw);
        let mut effective = document(json!({"caption":"inherited"}));
        merge_layer(&mut effective, &layer.accepted);
        assert_eq!(
            effective.get("caption").and_then(SettingsValue::as_str),
            expected
        );
    }
}

#[test]
fn validation_and_export_use_the_owners_dynamic_record_shape() {
    let catalog = catalog();
    let schema = catalog.schema(SchemaKind::Effective);
    let record = &schema["properties"]["entries"]["additionalProperties"]["properties"];
    assert_eq!(record["label"]["type"], "string");
    assert!(record.get("internal").is_none());
    assert_eq!(schema["properties"]["caption"]["default"], "default");
    let layer = catalog.schema(SchemaKind::Layer);
    assert!(layer["properties"]["storedCaption"].is_object());
    assert!(layer["properties"].get("caption").is_none());

    for value in [
        json!({"entries":{"team.one":{"label":"blue"}}}),
        json!({"display":false}),
        json!({"display":{"one":"blue"}}),
    ] {
        let change = patch(value.clone());
        catalog
            .validate_change(WritableSource::Project, &Document::new(), &change)
            .unwrap();
        let raw = catalog
            .apply(WritableSource::Project, &Document::new(), &change, None)
            .unwrap();
        assert_eq!(
            catalog.project(ConfigSource::Project, &raw).accepted,
            document(value)
        );
    }
    for value in [
        json!({"entries":{"one":{"label":23}}}),
        json!({"display":{"one":false}}),
    ] {
        assert!(
            catalog
                .validate_change(WritableSource::Project, &Document::new(), &patch(value))
                .is_err()
        );
    }
}

#[test]
fn fixed_properties_and_extensions_obey_separate_rules() {
    let mut catalog = FieldCatalog::default();
    catalog
        .register(Registration::new(
            "test.options",
            declared_fields(
                r#"{
        "options":{"type":"object","properties":{
            "enabled":{"type":"boolean"},"internal":{"type":"string","writeOnly":true}
        },"additionalProperties":{"type":"string"}}
    }"#,
            ),
        ))
        .unwrap();
    let public = json!({"options":{"enabled":true,"label":"dev"}});
    let original = document(json!({"options":{"internal":"preserved"}}));
    catalog
        .validate_change(WritableSource::User, &original, &patch(public.clone()))
        .unwrap();
    let raw = catalog
        .apply(
            WritableSource::User,
            &original,
            &patch(public.clone()),
            None,
        )
        .unwrap();
    assert_eq!(raw["options"]["internal"], "preserved");
    let layer = catalog.project(ConfigSource::User, &raw);
    assert_eq!(layer.accepted, document(public));
    assert!(layer.diagnostics.is_empty());
    assert!(catalog.effective_diagnostics(&layer.accepted).is_empty());
    for (value, path) in [
        (
            json!({"options":{"enabled":"yes","label":"dev"}}),
            "options.enabled",
        ),
        (json!({"options":{"enabled":true,"label":17}}), "options"),
    ] {
        let issues = catalog
            .project(ConfigSource::User, &document(value))
            .diagnostics;
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].path, path);
    }
    let layer_schema = catalog.schema(SchemaKind::Layer);
    let object = &layer_schema["properties"]["options"]["anyOf"][0];
    assert!(object["properties"]["enabled"].is_object());
    assert!(object["properties"].get("internal").is_none());
    assert_eq!(object["additionalProperties"]["anyOf"][0]["type"], "string");
}

#[test]
fn dotted_and_nested_fixed_fields_share_their_implicit_object_type() {
    for nested in [false, true] {
        let mut fields = declared_fields(
            r#"{"options":{"type":"object","additionalProperties":{"type":"string"}}}"#,
        );
        if nested {
            fields[0].properties.extend([
                FieldSpec::boolean("enabled"),
                FieldSpec::boolean("layout.compact"),
            ]);
        } else {
            fields.extend([
                FieldSpec::boolean("options.enabled"),
                FieldSpec::boolean("options.layout.compact"),
            ]);
        }
        let mut catalog = FieldCatalog::default();
        catalog
            .register(Registration::new("example", fields.clone()))
            .unwrap();
        let values =
            document(json!({"options":{"enabled":true,"layout":{"compact":false},"label":"ok"}}));
        assert!(validate_registered_fields(&fields, None, &values).is_empty());
        assert_eq!(
            catalog.project(ConfigSource::Project, &values).accepted,
            values
        );
        let invalid = document(json!({"options":{"layout":42}}));
        assert_eq!(
            validate_registered_fields(&fields, None, &invalid)[0].path,
            "options.layout"
        );
        assert_eq!(
            catalog.project(ConfigSource::Project, &invalid).diagnostics[0].path,
            "options.layout"
        );
        let layer = catalog.schema(SchemaKind::Layer);
        let layout = &layer["properties"]["options"]["anyOf"][0]["properties"]["layout"];
        assert_eq!(layout["type"], json!(["object", "null"]));
        assert!(layout["properties"]["compact"].is_object());
    }
}

#[test]
fn union_object_branches_use_layer_masks_and_array_items_remain_complete() {
    let object = json!({"type":"object","required":["enabled"],"properties":{"enabled":{"type":"boolean"}},"additionalProperties":{"type":"string"}});
    let union = json!({"anyOf":[{"type":"boolean"},object]});
    let fields =
        declared_fields(&json!({"mode":union,"steps":{"type":"array","items":union}}).to_string());
    let mut catalog = FieldCatalog::default();
    catalog
        .register(Registration::new("example", fields.clone()))
        .unwrap();
    let partial = document(json!({"mode":{"label":null}}));
    assert!(validate_registered_fields(&fields, Some(ConfigSource::Project), &partial).is_empty());
    assert!(!validate_registered_fields(&fields, None, &partial).is_empty());
    let layer = catalog.schema(SchemaKind::Layer);
    let branch = &layer["properties"]["mode"]["anyOf"][0]["anyOf"][1];
    assert!(branch.get("required").is_none());
    assert_eq!(
        branch["additionalProperties"]["anyOf"][1],
        json!({"type":"null"})
    );
    let item = &layer["properties"]["steps"]["anyOf"][0]["items"]["anyOf"][1];
    assert_eq!(item["required"], json!(["enabled"]));
    assert_eq!(item["additionalProperties"], json!({"type":"string"}));
    let effective = catalog.schema(SchemaKind::Effective);
    assert_eq!(effective["properties"]["mode"]["anyOf"][1], *item);
}

#[test]
fn implicit_required_parents_and_private_descendants_follow_logical_paths() {
    let fields = vec![
        FieldSpec::string("implicit.name").required(),
        FieldSpec::object("optional").properties([FieldSpec::string("inner.name").required()]),
        FieldSpec::object("internal").private(),
        FieldSpec::string("internal.note"),
    ];
    let mut catalog = FieldCatalog::default();
    catalog
        .register(Registration::new("example", fields.clone()))
        .unwrap();
    let empty = Document::new();
    let issues = validate_registered_fields(&fields, None, &empty);
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0].path, "implicit.name");
    assert!(validate_registered_fields(&fields, Some(ConfigSource::Project), &empty).is_empty());
    let schema = catalog.schema(SchemaKind::Effective);
    assert_eq!(schema["required"], json!(["implicit"]));
    assert_eq!(
        schema["properties"]["optional"]["required"],
        json!(["inner"])
    );
    assert!(schema["properties"].get("internal").is_none());
    let raw = document(json!({"internal":{"note":"preserved"}}));
    assert!(
        !catalog
            .project(ConfigSource::User, &raw)
            .values
            .contains_key("internal")
    );
}

#[test]
fn union_on_an_open_object_preserves_its_own_constraints_and_fixed_properties() {
    let fields = declared_fields(
        r#"{"options":{"type":"object","anyOf":[{"type":"object","additionalProperties":{}}],"properties":{"enabled":{"type":"boolean"}},"additionalProperties":{"type":"string"}}}"#,
    );
    let mut catalog = FieldCatalog::default();
    catalog
        .register(Registration::new("example", fields.clone()))
        .unwrap();
    let invalid = document(json!({"options":{"enabled":true,"label":1}}));
    assert!(!validate_registered_fields(&fields, None, &invalid).is_empty());
    let schema = catalog.schema(SchemaKind::Effective);
    assert_eq!(
        schema["properties"]["options"]["properties"]["enabled"]["type"],
        "boolean"
    );
    assert_eq!(
        schema["properties"]["options"]["additionalProperties"]["type"],
        "string"
    );
}

#[test]
fn an_invalid_public_value_can_be_repaired_without_exposing_or_changing_hidden_data() {
    let catalog = catalog();
    let raw = document(json!({"display":42,"future":"preserved"}));
    assert!(
        !catalog
            .project(ConfigSource::User, &raw)
            .values
            .contains_key("display")
    );
    let repair = patch(json!({"display":false}));
    catalog
        .validate_change(WritableSource::User, &raw, &repair)
        .unwrap();
    assert_eq!(
        catalog
            .apply(WritableSource::User, &raw, &repair, None)
            .unwrap(),
        document(json!({"display":false,"future":"preserved"}))
    );
    assert!(matches!(
        catalog.validate_change(WritableSource::User, &raw, &patch(json!({"display":43}))),
        Err(SettingsError::Validation(_))
    ));

    let mut catalog = FieldCatalog::default();
    catalog
        .register(Registration::new(
            "test.records",
            declared_fields(
                r#"{
        "choice":{"anyOf":[{"type":"boolean"},{"type":"object","properties":{
            "label":{"type":"string"},"internal":{"type":"string","writeOnly":true}
        }}]},
        "items":{"type":"object","additionalProperties":{
            "anyOf":[{"type":"number"},{"type":"boolean"}]
        }}
    }"#,
            ),
        ))
        .unwrap();
    let raw = document(
        json!({"choice":{"label":42,"internal":"private","future":123},
        "items":{"a.b":"invalid"}}),
    );
    let repair = patch(json!({"choice":{"label":"ready"},"items":{"a.b":true}}));
    catalog
        .validate_change(WritableSource::Project, &raw, &repair)
        .unwrap();
    let saved = catalog
        .apply(WritableSource::Project, &raw, &repair, None)
        .unwrap();
    assert_eq!(
        saved["choice"],
        json!({"label":"ready","internal":"private","future":123})
    );
    assert_eq!(saved["items"]["a.b"], true);
    for value in [
        json!({"choice":false}),
        json!({"choice":{"label":"ready","internal":"changed"}}),
        json!({"choice":{"label":"ready","future":null}}),
    ] {
        assert!(matches!(
            catalog.validate_change(WritableSource::Project, &raw, &patch(value)),
            Err(SettingsError::InvalidRequest(_))
        ));
    }
}

#[test]
fn editing_a_dynamic_record_preserves_unknown_private_and_redacted_properties() {
    let catalog = catalog();
    let raw = document(json!({
        "unregistered":"hidden",
        "entries":{"team.one":{"label":"blue","future":"hidden","internal":"hidden",
            "options":{"apiKey":"hidden","color":"red"}}}
    }));
    assert_eq!(
        catalog.project(ConfigSource::User, &raw).values,
        document(json!({"entries":{"team.one":{"label":"blue","options":{"color":"red"}}}}))
    );
    let change = patch(json!({"entries":{"team.one":{"label":"green"}}}));
    catalog
        .validate_change(WritableSource::User, &raw, &change)
        .unwrap();
    let saved = catalog
        .apply(WritableSource::User, &raw, &change, None)
        .unwrap();
    let mut expected = raw.clone();
    expected.get_mut("entries").unwrap()["team.one"]["label"] = "green".into();
    assert_eq!(saved, expected);

    for edit in [
        json!({"entries":{"team.one":{"internal":"changed"}}}),
        json!({"entries":{"team.one":{"options":{"apiKey":null}}}}),
        json!({"entries":{"team.one":null}}),
    ] {
        assert!(
            catalog
                .validate_change(WritableSource::User, &raw, &patch(edit))
                .is_err()
        );
    }
}

#[test]
fn malformed_objects_retain_data_hidden_by_any_plausible_union_branch() {
    let mut catalog = FieldCatalog::default();
    catalog
        .register(Registration::new(
            "test.modes",
            declared_fields(
                r#"{
        "mode":{"anyOf":[
            {"type":"object","properties":{
                "kind":{"enum":["local"]},"detail":{"type":"string","writeOnly":true}
            }},
            {"type":"object","properties":{
                "kind":{"enum":["public"]},"detail":{"type":"string"}
            }}
        ]},
        "options":{"type":"object","properties":{"enabled":{"type":"boolean"}}}
    }"#,
            ),
        ))
        .unwrap();
    let raw = document(json!({"mode":{"kind":"unexpected","detail":"protected"},"options":42}));
    let repair = patch(json!({"mode":{"kind":"local"},"options":{"enabled":true}}));
    catalog
        .validate_change(WritableSource::User, &raw, &repair)
        .unwrap();
    let saved = catalog
        .apply(WritableSource::User, &raw, &repair, None)
        .unwrap();
    assert_eq!(
        saved,
        document(json!({"mode":{"kind":"local","detail":"protected"},"options":{"enabled":true}}))
    );
    for value in [
        json!({"mode":{"kind":"public"}}),
        json!({"mode":{"kind":"local","detail":null}}),
    ] {
        assert!(matches!(
            catalog.validate_change(WritableSource::User, &raw, &patch(value)),
            Err(SettingsError::InvalidRequest(_))
        ));
    }
}

#[test]
fn replacing_a_union_cannot_relocate_protected_array_items_into_object_keys() {
    let mut catalog = FieldCatalog::default();
    catalog
        .register(Registration::new(
            "test.forms",
            declared_fields(
                r#"{
        "forms":{"anyOf":[
            {"type":"array","items":{"type":"object","properties":{
                "note":{"type":"string","writeOnly":true},"label":{"type":"string"}}}},
            {"type":"object","additionalProperties":{"type":"object","properties":{
                "note":{"type":"string","writeOnly":true},"label":{"type":"string"}}}}
        ]}
    }"#,
            ),
        ))
        .unwrap();
    let raw = document(json!({"forms":[{"note":"protected","label":"old"}]}));
    let change = SettingsMutation::Edits(vec![SettingsEdit::Set {
        path: "forms".into(),
        value: json!({"0":{"note":"protected","label":"new"}}).into(),
    }]);
    assert!(matches!(
        catalog.validate_change(WritableSource::User, &raw, &change),
        Err(SettingsError::InvalidRequest(_))
    ));
}

#[test]
fn a_reused_storage_name_migrates_only_the_historical_type() {
    let catalog = catalog();
    for (raw, expected) in [
        (
            json!({"entries":"one","future":7}),
            json!({"selection":"one","future":7}),
        ),
        (
            json!({"entries":"old","selection":null}),
            json!({"selection":null}),
        ),
    ] {
        assert_eq!(
            catalog.migrate(ConfigSource::User, &document(raw)).unwrap(),
            document(expected)
        );
    }
    let modern = document(json!({"entries":{"one":{"label":"x"}},"selection":"one"}));
    assert_eq!(
        catalog.migrate(ConfigSource::User, &modern).unwrap(),
        modern
    );
    assert_eq!(
        catalog
            .apply(
                WritableSource::User,
                &modern,
                &patch(json!({"selection":null})),
                None
            )
            .unwrap(),
        document(json!({"entries":{"one":{"label":"x"}}}))
    );
    assert!(
        catalog
            .validate_change(
                WritableSource::User,
                &modern,
                &patch(json!({"entries":"old"}))
            )
            .is_err()
    );
}

#[test]
fn plugin_chooses_when_and_how_to_validate_its_schema() {
    let spec = [
        FieldSpec::object("sandbox").properties([FieldSpec::boolean("enabled").required()]),
        FieldSpec::number("temperature").range(0., 2.),
        FieldSpec::integer("steps"),
    ];
    fn val(s: &str) -> Document {
        serde_json::from_str(s).unwrap()
    }
    assert!(
        validate_registered_fields(
            &spec,
            Some(ConfigSource::Project),
            &val(r#"{"sandbox":{},"temperature":null,"steps":1.0}"#)
        )
        .is_empty()
    );
    let issues = validate_registered_fields(
        &spec,
        None,
        &val(r#"{"sandbox":{},"temperature":3,"steps":0.1}"#),
    );
    assert_eq!(
        issues.iter().map(|i| i.path.as_str()).collect::<Vec<_>>(),
        ["sandbox.enabled", "temperature", "steps"]
    );
}

#[test]
fn owner_decimal_bounds_are_checked_without_rounding_user_input() {
    let fields = [FieldSpec::number("temperature").range(-2., 2.)];
    for n in [
        "2.00000000000000000001",
        "-2.00000000000000000001",
        "1e99999999999999999999999999",
    ] {
        let input: Document = serde_json::from_str(&format!(r#"{{"temperature":{n}}}"#)).unwrap();
        assert_eq!(validate_registered_fields(&fields, None, &input).len(), 1);
    }
}
