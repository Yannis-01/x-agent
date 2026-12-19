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
