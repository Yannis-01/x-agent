use core_contracts::settings::*;
use serde_json::json;
use std::str::FromStr;

#[test]
fn write_contract_requires_one_edit_form_and_target_layer_hash() {
    let h = LayerHash::from_bytes([7; 32]);
    let patch = WriteFields::patch(WritableSource::Project, h, Document::new());
    let valid = json!({"source":"projectSettings","hash":h,"patch":{}});
    assert_eq!(serde_json::to_value(&patch).unwrap(), valid);
    assert_eq!(
        serde_json::from_value::<WriteFields>(valid.clone()).unwrap(),
        patch
    );
    for bad in [
        json!({"source":"projectSettings","patch":{}}),
        json!({"source":"flagSettings","hash":h,"patch":{}}),
        json!({"source":"projectSettings","hash":h,"patch":null,"edits":[]}),
        json!({"source":"projectSettings","hash":h,"edits":null}),
        json!({"source":"projectSettings","hash":h,"patch":{},"edits":[]}),
        json!({"source":"projectSettings","hash":h}),
        json!({"source":"projectSettings","hash":h,"patch":{},"owner":"other"}),
    ] {
        assert!(serde_json::from_value::<WriteFields>(bad).is_err());
    }
    let duplicate = format!(
        r#"{{"source":"projectSettings","hash":"{h}","patch":{{"model":"a","model":"b"}}}}"#
    );
    assert!(serde_json::from_str::<WriteFields>(&duplicate).is_err());
    assert!(LayerHash::from_str(&"FF".repeat(32)).is_err());
    assert_eq!(h.to_string().parse::<LayerHash>().unwrap(), h);
}

#[test]
fn direct_layer_and_full_views_serialize_without_variant_envelope() {
    let layer = ConfigLayer {
        source: ConfigSource::Project,
        status: LayerStatus::Missing,
        values: None,
        hash: Some(LayerHash::from_bytes([0; 32])),
    };
    let hash = EffectiveHash::from_bytes([9; 32]);
    let nested = LayerConfigView {
        layer: layer.clone(),
        effective_hash: hash,
        diagnostics: vec![],
    };
    let value = serde_json::to_value(ConfigRead::Layer(nested.clone())).unwrap();
    assert_eq!(
        value,
        json!({"source":"projectSettings","status":"missing","hash":layer.hash,"effective_hash":hash})
    );
    assert_eq!(
        serde_json::from_value::<ConfigRead>(value).unwrap(),
        ConfigRead::Layer(nested)
    );
    let view = WorkspaceConfigView {
        effective: Document::new(),
        effective_hash: hash,
        layers: vec![layer],
        diagnostics: vec![],
    };
    let val = serde_json::to_value(ConfigRead::Workspace(view.clone())).unwrap();
    assert_eq!(val.get("diagnostics"), Some(&json!([])));
    assert_eq!(
        serde_json::from_value::<ConfigRead>(val).unwrap(),
        ConfigRead::Workspace(view)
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
fn full_and_layer_wire_views_preserve_large_decimal_values() {
    let digits = "9182736455463728191029384756.987654321";
    let hash = EffectiveHash::from_bytes([1; 32]);
    let values = format!(r#"{{"precise":{digits}}}"#);
    for input in [
        format!(
            r#"{{"effective":{values},"layers":[],"diagnostics":[],"effective_hash":"{hash}"}}"#
        ),
        format!(
            r#"{{"values":{values},"source":"projectSettings","status":"included","effective_hash":"{hash}"}}"#
        ),
    ] {
        let output = serde_json::from_str::<ConfigRead>(&input).unwrap();
        let document = match &output {
            ConfigRead::Workspace(view) => &view.effective,
            ConfigRead::Layer(view) => view.layer.values.as_ref().unwrap(),
        };
        assert_eq!(document["precise"].as_number().unwrap().as_str(), digits);
        assert!(serde_json::to_string(&output).unwrap().contains(digits));
    }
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
