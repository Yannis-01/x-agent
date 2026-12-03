use super::*;
use core_contracts::{ModelAdapter, ModelListFuture};

#[test]
fn unrelated_settings_edits_preserve_discovered_routes() {
    use crate::replace_provider_snapshots;

    let declare = |second_key: &str| {
        let settings = serde_json::json!({"enterprise":{"providers":{
            "first":{"apiBaseUrl":"https://first.test/v1","apiKey":"fixture-one","mainModel":"main"},
            "second":{"apiBaseUrl":"https://second.test/v1","apiKey":second_key,"mainModel":"main"}
        }}}).to_string();
        CustomSettings::parse(Some(settings.as_bytes()), None)
            .unwrap()
            .prepare_chat(|_, _| Ok(Arc::new(TestGateway)))
            .unwrap()
            .unwrap()
            .1
    };
    let mut published =
        replace_provider_snapshots(declare("fixture-two"), &BTreeMap::new()).unwrap();
    for provider in published.values_mut() {
        provider.registration.info.models.push("discovered".into());
        provider
            .registration
            .adapters
            .insert("discovered".into(), Arc::new(TestAdapter));
    }
    let replacement = replace_provider_snapshots(declare("rotated-fixture"), &published).unwrap();
    assert!(
        replacement["first"]
            .registration
            .adapters
            .contains_key("discovered")
    );
    assert!(
        !replacement["second"]
            .registration
            .adapters
            .contains_key("discovered")
    );
}

#[test]
fn startup_prepares_all_eligible_providers_and_prefers_the_selected_model() {
    let user = br#"{
        "provider":"second","model":"shared",
        "enterprise":{"providers":{
            "first":{"apiBaseUrl":"https://first.test/v1","apiKey":"first-key",
                "mainModel":"shared","smallModel":"small","deepModel":"shared"},
            "second":{"apiBaseUrl":"https://second.test/v1","apiKey":"second-key",
                "mainModel":"main","smallModel":"shared"},
            "disabled":{"apiBaseUrl":"https://disabled.test/v1","apiKey":"disabled-key",
                "mainModel":"main","disabled":true},
            "responses":{"apiBaseUrl":"https://responses.test/v1","apiKey":"responses-key",
                "mainModel":"main","protocol":"openai-responses"},
            "incomplete":{"mainModel":"main"}
        }}
    }"#;
    let settings = CustomSettings::parse(Some(user), None).unwrap();
    let (selected, registrations) = settings
        .prepare_chat(|url, key| {
            assert!(matches!(
                (url, key),
                ("https://first.test/v1", "first-key") | ("https://second.test/v1", "second-key")
            ));
            Ok(Arc::new(TestGateway))
        })
        .unwrap()
        .unwrap();
    assert_eq!(selected.provider_id, "second");
    assert_eq!(selected.model_id, "shared");
    let [first, second] = registrations.as_slice() else {
        panic!("expected two Chat registrations");
    };
    assert_eq!(first.info.models, ["shared", "small"]);
    assert_eq!(second.info.models, ["main", "shared"]);
}

struct TestGateway;

impl CustomModelGateway for TestGateway {
    fn list_models(&self) -> ModelListFuture<'_> {
        panic!("static Settings registration must not fetch a remote catalog")
    }

    fn model_adapter(&self, _: &str) -> io::Result<Arc<dyn ModelAdapter>> {
        Ok(Arc::new(TestAdapter))
    }
}

struct TestAdapter;

impl ModelAdapter for TestAdapter {
    fn identity(&self) -> core_contracts::ModelAdapterIdentity {
        Default::default()
    }

    fn stream<'a>(
        &'a self,
        _: core_contracts::KernelModelRequest<'a>,
        _: core_contracts::CallContext,
    ) -> core_contracts::ModelChunkStream<'a> {
        Box::pin(futures_util::stream::empty())
    }
}

#[test]
fn legacy_entries_are_kept_out_of_the_new_provider_map() {
    let user = br#"{"providers":{"old":{
        "options":{"baseURL":"https://example.test/v1","apiKey":"cipher"},
        "models":{"model":{"id":"model"}}
    }}}"#;
    let settings = CustomSettings::parse(Some(user), None).unwrap();
    assert!(settings.providers.is_empty());
    let old = &settings.legacy_providers["old"];
    assert_eq!(old.base_url(), Some("https://example.test/v1"));
    assert_eq!(old.encrypted_api_key(), Some("cipher"));
    assert!(old.models.contains_key("model"));
}

#[test]
fn project_replaces_the_whole_provider_and_preserves_other_providers() {
    let user = br#"{"enterprise":{"providers":{
        "shared":{"apiBaseUrl":"https://example.test/v1","apiKey":"fixture","mainModel":"user"},
        "user-only":{"protocol":"openai"}
    }}}"#;
    let project = br#"{"enterprise":{"providers":{
        "shared":{"protocol":"openai-responses","disabled":true}
    }}}"#;
    let settings = CustomSettings::parse(Some(user), Some(project)).unwrap();
    let shared = &settings.providers["shared"];
    assert_eq!(shared.protocol(), ModelProtocol::OpenAiResponses);
    assert!(shared.disabled);
    assert!(shared.api_base_url.is_none());
    assert!(shared.main_model.is_none());
    assert!(shared.plaintext_api_key().is_none());
    assert_eq!(
        settings.providers["user-only"].protocol(),
        ModelProtocol::OpenAiChat
    );
}

#[test]
fn encrypted_key_takes_precedence_and_unknown_protocol_survives() {
    let user = br#"{"enterprise":{"providers":{
        "legacy-codec":{"protocol":"anthropic","apiKey":"fixture","encryptedApiKey":"cipher"},
        "default":{}
    }}}"#;
    let settings = CustomSettings::parse(Some(user), None).unwrap();
    let legacy = &settings.providers["legacy-codec"];
    assert_eq!(legacy.protocol(), ModelProtocol::Unregistered("anthropic"));
    assert_eq!(legacy.encrypted_api_key(), Some("cipher"));
    assert!(legacy.plaintext_api_key().is_none());
    assert_eq!(
        settings.providers["default"].protocol(),
        ModelProtocol::OpenAiChat
    );
}
