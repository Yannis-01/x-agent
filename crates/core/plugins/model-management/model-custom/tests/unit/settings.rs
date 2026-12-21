use super::*;
use core_contracts::{CustomModelGateway, ModelAdapter, ModelListFuture};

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
            .prepare_models_with_request_options(
                |_, _, _, _| Ok(Arc::new(TestGateway)),
                |_| panic!("the fixture uses a plaintext credential"),
                false,
                false,
                |profile| profile == "openai-chat",
            )
            .unwrap()
            .unwrap()
            .1
    };
    let mut published =
        replace_provider_snapshots(declare("fixture-two"), &BTreeMap::new(), None, None).unwrap();
    for provider in published.values_mut() {
        provider.registration.info.models.push("discovered".into());
        provider
            .registration
            .adapters
            .insert("discovered".into(), Arc::new(TestAdapter));
    }
    let replacement =
        replace_provider_snapshots(declare("rotated-fixture"), &published, None, None).unwrap();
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
        .prepare_models_with_request_options(
            |protocol, url, key, _| {
                assert!(matches!(
                    (protocol, url, key),
                    (
                        ModelProtocol::OpenAiChat,
                        "https://first.test/v1",
                        "first-key"
                    ) | (
                        ModelProtocol::OpenAiChat,
                        "https://second.test/v1",
                        "second-key"
                    ) | (
                        ModelProtocol::OpenAiResponses,
                        "https://responses.test/v1",
                        "responses-key"
                    )
                ));
                Ok(Arc::new(TestGateway))
            },
            |_| panic!("the fixture uses plaintext credentials"),
            false,
            false,
            |profile| matches!(profile, "openai-chat" | "openai-responses"),
        )
        .unwrap()
        .unwrap();
    assert_eq!(selected.provider_id.as_deref(), Some("second"));
    assert_eq!(selected.model_id, "shared");
    let [first, responses, second] = registrations.as_slice() else {
        panic!("expected two Chat registrations and one Responses registration");
    };
    assert_eq!(first.info.id, "first");
    assert_eq!(first.info.models, ["shared", "small"]);
    assert_eq!(responses.info.id, "responses");
    assert_eq!(responses.info.models, ["main"]);
    assert_eq!(second.info.id, "second");
    assert_eq!(second.info.models, ["main", "shared"]);
}

#[test]
fn invalid_addresses_are_isolated_before_credentials_or_gateway_construction() {
    let user = br#"{
        "provider":"bad",
        "model":"bad-model",
        "enterprise":{"providers":{
            "bad":{"apiBaseUrl":"https://bad.test/v1?invalid=true","encryptedApiKey":"fixture","mainModel":"bad-model"},
            "good":{"apiBaseUrl":"https://good.test/v1","apiKey":"fixture","mainModel":"good-model"}
        }},
        "providers":{"legacy":{
            "options":{"baseURL":"ftp://legacy.test/v1","apiKey":"fixture"},
            "models":{"legacy-model":{}}
        }}
    }"#;
    let settings = CustomSettings::parse(Some(user), None).unwrap();
    let (default, registrations) = settings
        .prepare_models_with_request_options(
            |_, url, _, _| {
                assert_eq!(url, "https://good.test/v1");
                Ok(Arc::new(TestGateway))
            },
            |_| panic!("invalid gateways must be skipped before credential loading"),
            false,
            false,
            |_| true,
        )
        .unwrap()
        .unwrap();
    assert_eq!(registrations.len(), 1);
    assert_eq!(registrations[0].info.id, "good");
    assert_eq!(default.provider_id.as_deref(), Some("good"));
    assert_eq!(default.model_id, "good-model");
    assert!(settings.providers.contains_key("bad"));
    assert!(settings.legacy_providers.contains_key("legacy"));
}

#[test]
fn gateway_failures_isolate_modern_and_legacy_providers() {
    let user = br#"{
        "provider":"bad","model":"bad",
        "enterprise":{"providers":{
            "bad":{"apiBaseUrl":"https://bad.test","apiKey":"fixture","mainModel":"bad"},
            "good":{"apiBaseUrl":"https://good.test","apiKey":"fixture","mainModel":"good"}
        }},
        "providers":{"legacy":{"options":{"baseURL":"https://legacy.test","apiKey":"cipher"},
            "models":{"legacy":{}}}}
    }"#;
    let settings = CustomSettings::parse(Some(user), None).unwrap();
    let (default, registrations) = settings
        .prepare_models_with_request_options(
            |_, url, _, _| match url {
                "https://bad.test" => Err(io::ErrorKind::InvalidInput.into()),
                "https://legacy.test" => Err(io::ErrorKind::ConnectionRefused.into()),
                "https://good.test" => Ok(Arc::new(TestGateway)),
                _ => unreachable!(),
            },
            |_| Ok(Zeroizing::new("fixture".to_owned())),
            false,
            false,
            |_| true,
        )
        .unwrap()
        .unwrap();
    assert_eq!(registrations.len(), 1);
    assert_eq!(registrations[0].info.id, "good");
    assert_eq!(default.provider_id.as_deref(), Some("good"));
    assert!(settings.providers.contains_key("bad"));
}

#[test]
fn gateway_isolation_does_not_swallow_decryption_or_unrelated_io_errors() {
    let user = br#"{"enterprise":{"providers":{"test":{
        "apiBaseUrl":"https://example.test","encryptedApiKey":"cipher","mainModel":"model"
    }}}}"#;
    let settings = CustomSettings::parse(Some(user), None).unwrap();
    for decrypt_fails in [true, false] {
        let result = settings.prepare_models_with_request_options(
            |_, _, _, _| Err(io::ErrorKind::PermissionDenied.into()),
            |_| {
                if decrypt_fails {
                    Err(io::ErrorKind::InvalidInput.into())
                } else {
                    Ok(Zeroizing::new("fixture".to_owned()))
                }
            },
            false,
            false,
            |_| true,
        );
        let expected = if decrypt_fails {
            io::ErrorKind::InvalidInput
        } else {
            io::ErrorKind::PermissionDenied
        };
        assert_eq!(result.err().unwrap().kind(), expected);
    }
}

#[test]
fn provider_request_options_are_scoped_and_enterprise_auto_targets_are_ignored() {
    let user = br#"{
        "enterprise":{"providers":{
            "my-provider":{
                "provider":"openai","protocol":"openai",
                "apiBaseUrl":"https://first.test/v1","apiKey":"fixture-one",
                "mainModel":"Model-Main","smallModel":"Model-Small",
                "deepModel":"Model-Deep","vlModel":"Model-VL",
                "temperature":0.7,"topP":0.9,
                "headers":{"X-Custom-Header":"fixture-value"},
                "autoModels":[{"id":"auto-model","label":"Auto Model",
                    "routes":{"large":"Model-Main","medium":"Model-Small","small":"org/other"}}],
                "modelCapabilities":{
                    "Model-Main":{"contextWindow":128000,"maxOutputTokens":8192},
                    "Model-Small":{"contextWindow":32000,"maxOutputTokens":4096},
                    "Model-Deep":{"contextWindow":128000,"maxOutputTokens":16384},
                    "Model-VL":{"contextWindow":64000,"maxOutputTokens":8192}
                }
            },
            "second":{
                "provider":"openai-responses","protocol":"openai-chat",
                "apiBaseUrl":"https://second.test/v1","apiKey":"fixture-two",
                "mainModel":"Model-Main"
            }
        }}
    }"#;
    let settings = CustomSettings::parse(Some(user), None).unwrap();
    let provider = &settings.providers["my-provider"];
    assert_eq!(provider.provider_kind(), Some("openai"));
    let (default, registered) = settings
        .prepare_models_with_request_options(
            |protocol, url, _, options| {
                assert_eq!(protocol, ModelProtocol::OpenAiChat);
                if url == "https://first.test/v1" {
                    assert_eq!(options.temperature, Some(0.7));
                    assert_eq!(options.top_p, Some(0.9));
                    assert_eq!(options.headers.unwrap()["X-Custom-Header"], "fixture-value");
                } else {
                    assert_eq!(url, "https://second.test/v1");
                    assert_eq!(options.temperature, None);
                    assert_eq!(options.top_p, None);
                    assert!(options.headers.unwrap().is_empty());
                }
                Ok(Arc::new(TestGateway))
            },
            |_| panic!("the fixture uses a plaintext credential"),
            false,
            false,
            |profile| profile == "openai-chat",
        )
        .unwrap()
        .unwrap();
    assert_eq!(default.provider_id.as_deref(), Some("my-provider"));
    let [first, second] = registered.as_slice() else {
        panic!("expected two Providers");
    };
    assert_eq!(
        first.info.models,
        ["Model-Main", "Model-Small", "Model-Deep", "Model-VL"]
    );
    for (model, context, output) in [
        ("Model-Main", 128_000, 8_192),
        ("Model-Small", 32_000, 4_096),
        ("Model-Deep", 128_000, 16_384),
        ("Model-VL", 64_000, 8_192),
    ] {
        let capabilities = first.adapters[model].model_capabilities();
        assert_eq!(capabilities.context_window, Some(context));
        assert_eq!(capabilities.max_output_tokens, Some(output));
    }
    assert_eq!(second.info.models, ["Model-Main"]);
}

#[test]
fn custom_chat_attempt_limit_distinguishes_missing_options_and_explicit_zero() {
    use codeagent_plugin_cac_llm::HttpsModelGateway;
    for (retry, attempts) in [
        (None, 11),
        (Some(serde_json::json!(0)), 1),
        (Some(serde_json::json!({})), 3),
        (Some(serde_json::json!({"enabled":true})), 3),
        (Some(serde_json::json!({"enabled":false,"maxRetries":5})), 1),
        (Some(serde_json::json!({"maxRetries":0})), 1),
        (Some(serde_json::json!({"maxRetries":2})), 3),
    ] {
        let mut settings = serde_json::json!({"enterprise":{"providers":{"gateway":{
            "apiBaseUrl":"https://gateway.example/v1","apiKey":"fixture","mainModel":"hy4",
            "smallModel":"known","modelDefaults":{"known":{"thinkingFormat":"openai"}}
        }}}});
        if let Some(retry) = retry {
            settings["enterprise"]["providers"]["gateway"]["retry"] = retry;
        }
        let (_, registrations) = CustomSettings::parse(Some(settings.to_string().as_bytes()), None)
            .unwrap()
            .prepare_models_with_request_options(
                |_, url, key, _| Ok(Arc::new(HttpsModelGateway::new(url, key)?)),
                |_| panic!("the fixture uses a plaintext credential"),
                false,
                false,
                |profile| profile == "openai-chat",
            )
            .unwrap()
            .unwrap();
        let models = &registrations[0].adapters;
        assert_eq!(models["hy4"].retry_max_attempts().get(), attempts);
        assert_eq!(models["known"].retry_max_attempts().get(), attempts);
    }
}

#[test]
fn model_settings_register_authoritative_capabilities_with_per_field_precedence() {
    let user = br#"{"enterprise":{
        "modelCapabilities":{"org/main":{"contextWindow":8192,"maxOutputTokens":80}},
        "providers":{"custom":{
            "apiBaseUrl":"https://custom.test/v1","apiKey":"fixture","mainModel":"org/main",
            "smallModel":"unknown","retry":{"maxRetries":2},
            "modelCapabilities":{"org/main":{"contextWindow":4096,"inputModalities":["text","image"]}}
        }}
    }}"#;
    let (_, registrations) = CustomSettings::parse(Some(user), None)
        .unwrap()
        .prepare_models_with_request_options(
            |_, _, _, _| Ok(Arc::new(TestGateway)),
            |_| panic!("the fixture uses a plaintext credential"),
            false,
            false,
            |profile| profile == "openai-chat",
        )
        .unwrap()
        .unwrap();
    let main = &registrations[0].adapters["org/main"];
    let capabilities = main.model_capabilities();
    assert_eq!(capabilities.context_window, Some(4096));
    assert_eq!(capabilities.max_output_tokens, Some(80));
    assert_eq!(
        capabilities.input_modalities,
        Some(vec![Modality::Text, Modality::Image])
    );
    assert_eq!(main.retry_max_attempts().get(), 3);
    assert_eq!(
        registrations[0].adapters["unknown"].model_capabilities(),
        ModelCapabilities::default()
    );
}

#[test]
fn named_profiles_are_resolved_before_credential_lookup() {
    let user = br#"{"enterprise":{"providers":{
        "builtin":{"apiBaseUrl":"https://example.test/v1","apiKey":"fixture","mainModel":"main"},
        "registered":{"protocol":"private-codec","apiBaseUrl":"https://example.test/v1",
            "apiKey":"fixture","mainModel":"named"},
        "unregistered":{"protocol":"unknown-codec","apiBaseUrl":"https://example.test/v1",
            "encryptedApiKey":"ignored","mainModel":"ignored"}
    }}}"#;
    let (_, registrations) = CustomSettings::parse(Some(user), None)
        .unwrap()
        .prepare_models_with_request_options(
            |protocol, _, _, _| {
                assert!(matches!(
                    protocol.profile(),
                    "openai-chat" | "private-codec"
                ));
                Ok(Arc::new(TestGateway))
            },
            |_| panic!("unregistered routes do not use credentials"),
            false,
            false,
            |profile| matches!(profile, "openai-chat" | "private-codec"),
        )
        .unwrap()
        .unwrap();
    assert_eq!(registrations.len(), 2);
    assert_eq!(registrations[0].provider_id(), "builtin");
    assert_eq!(registrations[1].provider_id(), "registered");
}

struct TestGateway;

impl model_providers_contracts::model_defaults::SettingsModelGateway for TestGateway {}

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
fn trusted_documents_merge_selectors_independently_without_inheriting_credentials() {
    let user: Document = serde_json::from_str(
        r#"{
        "provider":"user","model":"user-model",
        "enterprise":{"providers":{
            "shared":{"apiKey":"fixture","apiBaseUrl":"https://user.test/v1","mainModel":"old"},
            "user":{"mainModel":"user-model"}
        }}
    }"#,
    )
    .unwrap();
    let mut local: Document = serde_json::from_str(r#"{
        "provider":"shared",
        "enterprise":{"providers":{"shared":{"mainModel":"new","apiBaseUrl":"https://local.test/v1"}}}
    }"#).unwrap();
    let merged = CustomSettings::from_documents(Some(&user), Some(&local)).unwrap();
    let selected = merged.selected.unwrap();
    assert_eq!(selected.provider_id.as_deref(), Some("shared"));
    assert_eq!(selected.model_id, "user-model");
    assert!(merged.providers.contains_key("user"));
    let shared = &merged.providers["shared"];
    assert!(shared.from_project);
    assert!(shared.plaintext_api_key().is_none());
    assert_eq!(shared.main_model.as_deref(), Some("new"));
    local.insert("model".into(), "new".into());
    let selected = CustomSettings::from_documents(Some(&user), Some(&local))
        .unwrap()
        .selected
        .unwrap();
    assert_eq!(selected.provider_id.as_deref(), Some("shared"));
    assert_eq!(selected.model_id, "new");
}

#[test]
fn encrypted_key_takes_precedence_and_unknown_protocol_survives() {
    let user = br#"{"enterprise":{"providers":{
        "legacy-codec":{"protocol":"anthropic","apiKey":"fixture","encryptedApiKey":"cipher"},
        "default":{}
    }}}"#;
    let settings = CustomSettings::parse(Some(user), None).unwrap();
    let legacy = &settings.providers["legacy-codec"];
    assert_eq!(legacy.protocol(), ModelProtocol::Named("anthropic"));
    assert_eq!(legacy.encrypted_api_key(), Some("cipher"));
    assert!(legacy.plaintext_api_key().is_none());
    assert_eq!(
        settings.providers["default"].protocol(),
        ModelProtocol::OpenAiChat
    );
}

#[test]
fn bare_settings_model_uses_exact_id_and_only_breaks_ties_with_a_matching_hint() {
    let select = |model: &str, provider: Option<&str>, active: &str| {
        let source = serde_json::json!({
            "model":model, "provider":provider,
            "enterprise":{"activeProvider":active,"providers":{
                "a":{"apiBaseUrl":"https://a.test","apiKey":"fixture","mainModel":"other","smallModel":"shared"},
                "b":{"apiBaseUrl":"https://b.test","apiKey":"fixture","mainModel":"family/ID","smallModel":"shared"}
            }}
        }).to_string();
        CustomSettings::parse(Some(source.as_bytes()), None)
            .unwrap()
            .prepare_models_with_request_options(
                |_, _, _, _| Ok(Arc::new(TestGateway)),
                |_| unreachable!(),
                false,
                false,
                |_| true,
            )
            .unwrap()
            .unwrap()
            .0
    };
    let unique = select("family/ID", None, "a");
    assert_eq!(unique.provider_id.as_deref(), Some("b"));
    assert_eq!(unique.model_id, "family/ID");
    assert_eq!(
        select("shared", None, "b").provider_id.as_deref(),
        Some("b")
    );
    assert_eq!(
        select("shared", Some("a"), "b").provider_id.as_deref(),
        Some("a")
    );
    for id in ["shared", "family/id", "stale"] {
        assert_eq!(select(id, None, "missing").model_id, "other");
    }
}

#[test]
fn same_named_providers_pin_separate_extensions_and_refresh_only_on_change() {
    use crate::replace_provider_snapshots;
    use codeagent_plugin_cac_llm::{HttpsCodecRegistry, HttpsModelGateway};
    let declare = |value: serde_json::Value, origin: &str| {
        let json = serde_json::json!({"enterprise":{"providers":{"one":{
            "apiBaseUrl":"https://fixture.invalid/v1","apiKey":"fixture","mainModel":"main",
            "extraBody":value,"metadataPassthrough":true,"extraMetadata":{"origin":origin}
        }}}})
        .to_string();
        CustomSettings::parse(None, Some(json.as_bytes()))
            .unwrap()
            .prepare_models_with_request_options(
                |profile, url, key, _| {
                    Ok(Arc::new(HttpsModelGateway::with_profile(
                        url,
                        key,
                        profile.profile(),
                        HttpsCodecRegistry::builtins(),
                    )?))
                },
                |_| unreachable!(),
                false,
                true,
                |_| true,
            )
            .unwrap()
            .unwrap()
            .1
    };
    let original = || declare(serde_json::json!({"top_k":4}), "a");
    let published = replace_provider_snapshots(original(), &BTreeMap::new(), None, None).unwrap();
    let old = &published["one"].registration.adapters["main"];
    let retry = replace_provider_snapshots(original(), &published, None, None).unwrap();
    assert!(Arc::ptr_eq(
        old,
        &retry["one"].registration.adapters["main"]
    ));
    for (value, origin) in [
        (serde_json::json!({"top_k":5}), "a"),
        (serde_json::json!({"top_k":4}), "b"),
        (serde_json::json!([1]), "a"),
    ] {
        let next =
            replace_provider_snapshots(declare(value, origin), &published, None, None).unwrap();
        let changed = &next["one"].registration.adapters["main"];
        assert!(old.identity() != changed.identity());
    }
}

#[test]
fn retry_shorthand_accepts_only_zero_and_preserves_strict_object_validation() {
    use crate::provider_store::ProviderRetry;
    for input in [
        "1",
        "-1",
        "false",
        r#"{"maxRetries":-1}"#,
        r#"{"maxRetry":1}"#,
    ] {
        assert!(serde_json::from_str::<ProviderRetry>(input).is_err());
    }
    let disabled: ProviderRetry = serde_json::from_str("0").unwrap();
    assert_eq!(
        serde_json::to_value(disabled).unwrap(),
        serde_json::json!({"maxRetries":0})
    );
}
