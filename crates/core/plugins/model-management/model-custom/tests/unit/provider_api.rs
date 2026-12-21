use super::*;
use serde_json::json;

#[test]
fn model_edit_accepts_a_new_id_and_returns_the_new_model_identity() {
    let (provider, response_id, operation) = mutation(
        Operation::ModelEdit,
        json!({"providerID":"lab", "modelID":"old", "newModelID":"new", "context":32000}),
    )
    .unwrap();
    assert_eq!(provider, "lab");
    assert_eq!(response_id.as_deref(), Some("new"));
    let ProviderMutation::RenameModel {
        previous,
        id,
        fields,
    } = operation
    else {
        panic!("expected a single rename mutation");
    };
    assert_eq!(previous, "old");
    assert_eq!(id, "new");
    assert_eq!(
        serde_json::to_value(fields).unwrap(),
        json!({"contextWindow":32000})
    );
}

#[test]
fn editing_model_fields_without_a_new_id_keeps_the_existing_operation() {
    let (_, response_id, operation) = mutation(
        Operation::ModelEdit,
        json!({"providerID":"lab", "modelID":"old", "name":"Custom"}),
    )
    .unwrap();
    assert_eq!(response_id.as_deref(), Some("old"));
    let ProviderMutation::ConfigureModel { id, fields, add } = operation else {
        panic!("expected the existing edit mutation");
    };
    assert_eq!(id, "old");
    assert!(!add);
    assert_eq!(
        serde_json::to_value(fields).unwrap(),
        json!({"name":"Custom"})
    );
}

#[test]
fn provider_options_round_trip_and_edits_preserve_unrelated_fields() {
    let mut user = Document::new();
    let mut save = |op, options: Value| {
        let (id, _, change) =
            mutation(op, json!({"providerID":"sample","options":options})).unwrap();
        crate::provider_store::apply(&mut user, None, &id, change, |_| true, |_| false).unwrap();
        serde_json::to_value(&user).unwrap()["enterprise"]["providers"]["sample"].clone()
    };
    let stored = save(
        Operation::Add,
        json!({
            "baseURL":"https://fixture.invalid/v1",
            "extraBody":{"top_k":3},"extraMetadata":{"origin":"sample"},"metadataPassthrough":true
        }),
    );
    assert_eq!(stored["extraBody"]["top_k"], 3);
    assert_eq!(stored["extraMetadata"]["origin"], "sample");
    assert_eq!(stored["metadataPassthrough"], true);
    let changed = save(
        Operation::Edit,
        json!({"extraBody":{"tool_stream":true},"metadataPassthrough":false}),
    );
    assert_eq!(changed["extraBody"], json!({"tool_stream":true}));
    assert_eq!(changed["extraMetadata"], stored["extraMetadata"]);
    assert_eq!(changed["metadataPassthrough"], false);
    assert_eq!(
        save(Operation::Edit, json!({"extraMetadata":{}}))["extraMetadata"],
        json!({})
    );
    for bad in [
        json!({"extraBody":[1]}),
        json!({"extraMetadata":"invalid"}),
        json!({"metadataPassthrough":1}),
    ] {
        assert!(
            mutation(
                Operation::Edit,
                json!({"providerID":"sample","options":bad})
            )
            .is_err()
        );
    }
}
