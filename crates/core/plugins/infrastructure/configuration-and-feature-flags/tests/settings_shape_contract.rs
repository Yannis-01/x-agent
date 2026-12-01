use codeagent_plugin_configuration_and_feature_flags::settings::catalog::{
    FieldCatalog, SchemaKind, merge_layer,
};
use core_contracts::settings::{
    CompatEdit, ConfigSource, Document, FieldSpec, FieldType, ReadCompat, Registration,
    SettingsMutation, WritableSource, declared_fields,
};
use serde_json::{Value, json};

fn document(value: Value) -> Document {
    value.as_object().unwrap().clone()
}

fn patch(value: Value) -> SettingsMutation {
    SettingsMutation::Patch(document(value))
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
        assert_eq!(effective.get("caption").and_then(Value::as_str), expected);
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
    expected["entries"]["team.one"]["label"] = json!("green");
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
