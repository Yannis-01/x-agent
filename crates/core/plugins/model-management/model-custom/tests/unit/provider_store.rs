use super::*;
use serde_json::json;

fn document(json: &str) -> Document {
    serde_json::from_str(json).unwrap()
}

fn valid_url(url: &str) -> bool {
    url == "https://provider.example/v1"
}

#[test]
fn offline_catalog_lists_configured_ids_without_opening_a_gateway() {
    let user = document(
        r#"{
        "providers":{"legacy":{"models":{"one":{},"two":{}}}},
        "enterprise":{"providers":{
            "custom":{"mainModel":"first","smallModel":"fast",
                      "configuredModels":["first","more"],
                      "apiKey":"fixture","apiBaseUrl":"https://provider.example/v1"},
            "disabled":{"mainModel":"offline","disabled":true}
        }}
    }"#,
    );
    let rows = configured_models(
        &user,
        crate::ProviderManagementPolicy {
            valid_base_url: valid_url,
            has_environment_credential: |_| false,
            profile_available: |_| true,
            protect_credential: |_| unreachable!(),
        },
    )
    .unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].id, "custom");
    assert_eq!(rows[0].models, ["first", "fast", "more"]);
    assert_eq!(rows[0].default_model.as_deref(), Some("first"));
    assert_eq!(rows[0].unavailable_reason, None);
    assert_eq!(rows[1].unavailable_reason, Some("provider_disabled"));
    assert_eq!(rows[2].id, "legacy");
    assert_eq!(rows[2].models, ["one", "two"]);
}

#[test]
fn model_display_name_is_optional_and_uses_the_selected_provider() {
    let user = document(
        r#"{
            "enterprise":{"providers":{
                "named":{"modelCapabilities":{"model":{"name":" DeepSeek V4 Flash "}}},
                "unnamed":{"modelCapabilities":{"model":{"name":" "}}}
            }},
            "providers":{"legacy":{"models":{"model":{"name":"Legacy model"}}}}
        }"#,
    );

    assert_eq!(
        model_display_name(&user, "named", "model"),
        Some("DeepSeek V4 Flash")
    );
    assert_eq!(model_display_name(&user, "unnamed", "model"), None);
    assert_eq!(model_display_name(&user, "named", "another"), None);
    assert_eq!(
        model_display_name(&user, "legacy", "model"),
        Some("Legacy model")
    );
}

#[test]
fn provider_candidate_reason_reflects_registered_profiles() {
    let user = document(
        r#"{"enterprise":{"providers":{"lab":{
        "protocol":"private-codec","apiBaseUrl":"https://provider.example/v1","mainModel":"model"
    }}}}"#,
    );
    let reason = |registered| {
        declared_candidates_with_profiles(
            &user,
            valid_url,
            |_| false,
            |name| registered && name == "private-codec",
        )
        .unwrap()
        .providers["lab"]
            .unavailable_reason
    };
    assert_eq!(reason(false), CandidateUnavailable::ProtocolUnregistered);
    assert_eq!(reason(true), CandidateUnavailable::MissingCredential);
}

#[test]
fn a_project_entry_is_returned_instead_of_the_whole_same_name_user_entry() {
    let user = document(
        r#"{
            "enterprise":{"providers":{"same":{
                "apiBaseUrl":"https://provider.example/v1",
                "apiKey":"user-secret",
                "mainModel":"user-model"
            }}},
            "providers":{"legacy":{"options":{"apiKey":"legacy-encrypted"}}}
        }"#,
    );
    let project = document(
        r#"{"enterprise":{"providers":{"same":{"protocol":"openai-responses","disabled":true}}}}"#,
    );
    let summaries =
        serde_json::to_value(summaries(&user, Some(&project), valid_url).unwrap()).unwrap();
    assert_eq!(summaries[0]["provider_id"], "legacy");
    assert_eq!(summaries[0]["source"], "legacy");
    assert_eq!(summaries[0]["readonly"], true);
    assert_eq!(summaries[1]["provider_id"], "same");
    assert_eq!(summaries[1]["source"], "project");
    assert_eq!(summaries[1]["readonly_reason"], PROJECT_OVERRIDE);
    assert_eq!(summaries[1]["protocol"], "openai-responses");
    assert_eq!(summaries[1]["disabled"], true);
    assert_eq!(summaries[1]["api_base_url"], serde_json::Value::Null);
    assert_eq!(summaries[1]["main_model"], serde_json::Value::Null);
    assert_eq!(summaries[1]["credential_configured"], false);
    let serialized = summaries.to_string();
    assert!(!serialized.contains("user-secret") && !serialized.contains("legacy-encrypted"));
}

#[test]
fn project_legacy_and_builtin_are_rejected_before_draft_or_credential_changes() {
    let mut user = document(r#"{"enterprise":{"providers":{"same":{}}},"providers":{"old":{}}}"#);
    let before = user.clone();
    let project = document(r#"{"enterprise":{"providers":{"same":{}}}}"#);
    for (id, error) in [
        ("same", StoreError::ProjectOverride),
        ("old", StoreError::LegacyReadOnly),
        ("w3", StoreError::BuiltIn),
        ("missing", StoreError::NotFound),
    ] {
        let credential = serde_json::from_value(json!("fixture-only")).unwrap();
        assert_eq!(
            apply(
                &mut user,
                Some(&project),
                id,
                ProviderMutation::SetCredential(Some(credential)),
                valid_url,
                |_| panic!("denied mutation must not use the protector"),
                |_| false,
            ),
            Err(error)
        );
        assert_eq!(user, before);
    }
}

#[test]
fn credentials_are_protected_and_masking_does_not_replace_them() {
    let mut user = document(r#"{"enterprise":{"providers":{"lab":{"apiKey":"old-fixture"}}}}"#);
    let original = user.clone();
    let masked = serde_json::from_value(json!("******")).unwrap();
    apply(
        &mut user,
        None,
        "lab",
        ProviderMutation::SetCredential(Some(masked)),
        valid_url,
        |_| panic!("masked credential must not reach the protector"),
        |_| false,
    )
    .unwrap();
    assert_eq!(user, original);

    let replacement = serde_json::from_value(json!("fixture-key")).unwrap();
    apply(
        &mut user,
        None,
        "lab",
        ProviderMutation::SetCredential(Some(replacement)),
        valid_url,
        |value| {
            assert_eq!(value, "fixture-key");
            Ok("protected-fixture".into())
        },
        |_| false,
    )
    .unwrap();
    let row = &user["enterprise"]["providers"]["lab"];
    assert!(row.get("apiKey").is_none());
    assert_eq!(row["encryptedApiKey"].as_str(), Some("protected-fixture"));
}

#[test]
fn model_row_edits_preserve_model_id_and_unrelated_fields() {
    let mut user = document(
        r#"{"enterprise":{"providers":{"lab":{"modelCapabilities":{"org/model":{
            "contextWindow":4096,"maxOutputTokens":64,"vendorExtension":17
        }}}}},"unrelated":1234567890123456789012345678901234567890}"#,
    );
    let extension = user["unrelated"].clone();
    let patch = serde_json::from_value(json!({"maxOutputTokens":128,"thinking":true})).unwrap();
    apply(
        &mut user,
        None,
        "lab",
        ProviderMutation::SetModelRow("org/model".into(), patch),
        valid_url,
        |_| unreachable!(),
        |_| false,
    )
    .unwrap();
    let capabilities = &user["enterprise"]["providers"]["lab"]["modelCapabilities"];
    assert_eq!(capabilities["org/model"]["contextWindow"], json!(4096));
    assert_eq!(capabilities["org/model"]["maxOutputTokens"], json!(128));
    assert!(capabilities["org/model"].get("thinking").is_none());
    assert_eq!(capabilities["org/model"]["vendorExtension"], json!(17));
    assert_eq!(user["unrelated"], extension);
    apply(
        &mut user,
        None,
        "lab",
        ProviderMutation::RemoveModelRow("org/model".into()),
        valid_url,
        |_| unreachable!(),
        |_| false,
    )
    .unwrap();
    assert!(
        user["enterprise"]["providers"]["lab"]["modelCapabilities"]
            .get("org/model")
            .is_none()
    );
    assert_eq!(user["unrelated"], extension);
}
