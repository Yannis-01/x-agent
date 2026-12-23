use super::registry::HttpsCodecRegistrationError;
use super::*;
use crate::transport::{EVENT_STREAM, JSON, connection_failure, retry_after};
use agent_model_inference_support::{
    normalize_http_failure,
    sse::{SseTimers, body_frames},
};
use futures_util::stream;
use http::{HeaderMap, StatusCode};
use model_access_contracts::inference::{
    BlockHeader, Chunk, ContentBlockType, DecodeContext, FrameStream, ProtocolProfile,
};
use model_providers_contracts::model_defaults::ThinkingFormat;

use core_contracts::KernelMessage;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use std::time::{Duration, Instant, SystemTime};

const ENDPOINT: &str = "https://models.example.test/api/paas/v4/chat/completions";

impl HttpsModelProvider {
    fn new(endpoint: &str, model: String, bearer: &str) -> io::Result<Self> {
        let endpoint = parse_endpoint(endpoint)?;
        validate_model_id(&model)?;
        let bearer = parse_bearer(bearer)?;
        Ok(Self {
            error_mapper: None,
            reasoning: Arc::default(),
            client: https_client(),
            endpoint,
            base: None,
            model,
            bearer,
            request_options: Arc::default(),
            disable_thinking: false,
            defaults: ModelDefaults::default(),
            extensions: None,
            history: None,
            custom_output_budget: false,
            configured_output_limit: None,
            usage_mode: UsageMode::Strict,
            profile: HttpsModelProtocol::OpenAiChat.profile().into(),
            codec: Arc::new(
                HttpsModelProtocol::OpenAiChat
                    .registered(ProtocolProfile::openai_chat(), UsageMode::Strict),
            ),
            codecs: None,
            format: ResponseFormat::EventStream,
            hooks: None,
        })
    }

    fn with_thinking_disabled(mut self) -> Self {
        self.disable_thinking = true;
        self
    }
}

fn parse_endpoint(endpoint: &str) -> io::Result<Uri> {
    parse_gateway_uri(endpoint, false)
        .filter(|uri| uri.path() != "/")
        .ok_or_else(|| io::Error::new(
            io::ErrorKind::InvalidInput,
            "model endpoint must be an absolute HTTPS URL with a path and no user info or query",
        ))
}

#[test]
fn rejects_endpoints_that_cannot_be_used_as_fixed_https_destinations() {
    for endpoint in [
        "http://models.example.test/chat/completions",
        "/chat/completions",
        "https://models.example.test",
        "https://models.example.test:0/chat/completions",
        "https://user@models.example.test/chat/completions",
        "https://models.example.test/chat/completions?key=abc",
        "https://models.example.test/chat/completions#fragment",
    ] {
        assert_eq!(
            parse_endpoint(endpoint).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }
    assert_eq!(
        parse_endpoint(ENDPOINT).unwrap().path(),
        "/api/paas/v4/chat/completions"
    );
}

#[tokio::test]
async fn gateway_uses_one_fixed_origin_and_sensitive_credential_for_both_routes() {
    let gateway =
        HttpsModelGateway::new("https://models.example.test:9443/api/v1/", "gateway-test").unwrap();
    let catalog = gateway.list_request().unwrap();
    assert_eq!(catalog.method(), http::Method::GET);
    assert_eq!(
        catalog.uri(),
        "https://models.example.test:9443/api/v1/models"
    );
    assert_eq!(
        catalog.headers()[header::AUTHORIZATION],
        "Bearer gateway-test"
    );
    assert!(catalog.headers()[header::AUTHORIZATION].is_sensitive());
    assert_eq!(catalog.headers()[header::ACCEPT], JSON);

    let provider = gateway.model("zhipu/GLM".to_owned()).unwrap();
    assert_eq!(
        provider.endpoint,
        "https://models.example.test:9443/api/v1/chat/completions"
    );
    assert_eq!(provider.model, "zhipu/GLM");
    assert_eq!(provider.bearer, catalog.headers()[header::AUTHORIZATION]);
    assert!(provider.bearer.is_sensitive());
    assert!(matches!(provider.usage_mode, UsageMode::GatewayFinal));
    let direct = HttpsModelProvider::new(
        "https://models.example.test:9443/api/v1/chat/completions",
        "zhipu/GLM".to_owned(),
        "gateway-test",
    )
    .unwrap();
    assert!(matches!(direct.usage_mode, UsageMode::Strict));
    assert_ne!(
        provider.provider_identity().config_digest,
        direct.provider_identity().config_digest,
    );
}

#[tokio::test]
async fn gateway_request_options_reach_both_builtin_protocols_and_discovery() {
    let messages = [KernelMessage::User("hello".into())];
    let request = KernelModelRequest {
        messages: &messages,
        remaining_tokens: 40,
        remaining_cost_micros: 0,
    };
    for protocol in [
        HttpsModelProtocol::OpenAiChat,
        HttpsModelProtocol::OpenAiResponses,
    ] {
        let gateway = || {
            HttpsModelGateway::with_protocol(
                "https://models.example.test/v1",
                "gateway-test",
                protocol,
            )
            .unwrap()
        };
        let headers = BTreeMap::from([("X-Provider-Tenant".into(), "fixture-tenant".into())]);
        let configured = gateway()
            .with_request_options(&headers, Some(0.25), Some(0.75))
            .unwrap();
        let provider = configured.model("model".into()).unwrap();
        let catalog = configured.list_request().unwrap();
        let inference = provider
            .request(&request, ResponseFormat::EventStream)
            .unwrap();
        for request in [&catalog, &inference] {
            assert_eq!(request.headers()["x-provider-tenant"], "fixture-tenant");
            assert!(request.headers()["x-provider-tenant"].is_sensitive());
            assert_eq!(
                request.headers()[header::AUTHORIZATION],
                "Bearer gateway-test"
            );
        }
        let body = inference.into_body().collect().await.unwrap().to_bytes();
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["temperature"], 0.25);
        assert_eq!(body["top_p"], 0.75);

        let plain = gateway().model("model".into()).unwrap();
        let plain_request = plain
            .request(&request, ResponseFormat::EventStream)
            .unwrap();
        assert!(!plain_request.headers().contains_key("x-provider-tenant"));
        let body = plain_request
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes();
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert!(body.get("temperature").is_none());
        assert!(body.get("top_p").is_none());
        let digest = |gateway: HttpsModelGateway| {
            gateway
                .model("model".into())
                .unwrap()
                .provider_identity()
                .config_digest
        };
        assert_eq!(
            plain.provider_identity().config_digest,
            digest(
                gateway()
                    .with_request_options(&BTreeMap::new(), None, None)
                    .unwrap()
            ),
        );
        let configured_digest = digest(configured);
        assert_eq!(
            configured_digest,
            digest(
                gateway()
                    .with_request_options(
                        &BTreeMap::from([("x-provider-tenant".into(), "fixture-tenant".into())]),
                        Some(0.25),
                        Some(0.75),
                    )
                    .unwrap()
            ),
        );
        assert_ne!(
            configured_digest,
            digest(
                gateway()
                    .with_request_options(
                        &BTreeMap::from([("X-Provider-Tenant".into(), "another-tenant".into())]),
                        Some(0.25),
                        Some(0.75),
                    )
                    .unwrap()
            ),
        );
        assert_ne!(
            configured_digest,
            digest(
                gateway()
                    .with_request_options(&headers, Some(0.5), Some(0.75))
                    .unwrap()
            ),
        );
    }
}

#[tokio::test]
async fn gateway_rejects_invalid_or_protected_request_options() {
    let gateway =
        || HttpsModelGateway::new("https://models.example.test/v1", "gateway-test").unwrap();
    for name in [
        "Authorization",
        "HOST",
        "Content-Length",
        "Transfer-Encoding",
        "Accept",
        "Content-Type",
        "invalid name",
    ] {
        let headers = BTreeMap::from([(name.to_owned(), "fixture".to_owned())]);
        let error = gateway()
            .with_request_options(&headers, None, None)
            .err()
            .unwrap();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }
    for headers in [
        BTreeMap::from([("x-custom".into(), "fixture\r\nheader".into())]),
        BTreeMap::from([
            ("x-custom".into(), "one".into()),
            ("X-CUSTOM".into(), "two".into()),
        ]),
    ] {
        assert!(
            gateway()
                .with_request_options(&headers, None, None)
                .is_err()
        );
    }
    for (temperature, top_p) in [
        (Some(f64::NAN), None),
        (Some(2.01), None),
        (None, Some(-0.01)),
        (None, Some(1.01)),
    ] {
        assert!(
            gateway()
                .with_request_options(&BTreeMap::new(), temperature, top_p)
                .is_err()
        );
    }
}

#[test]
fn rejects_disallowed_gateway_base_urls_before_creating_client() {
    for base in [
        "http://models.example.test/v1",
        "/v1",
        "https://models.example.test:0/v1",
        "https://user@models.example.test/v1",
        "https://models.example.test/v1?key=abc",
        "https://models.example.test/v1#fragment",
    ] {
        let error = HttpsModelGateway::new(base, "gateway-test").err().unwrap();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert!(!error.to_string().contains(base));
    }
}

#[tokio::test]
async fn explicit_http_discovery_never_downgrades_an_https_address() {
    use axum::{Json, Router, routing::get};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let hits = Arc::new(AtomicUsize::new(0));
    let requested = Arc::clone(&hits);
    let router = Router::new().route(
        "/v1/models",
        get(move || async move {
            requested.fetch_add(1, Ordering::Relaxed);
            Json(json!({"data": [{"id": "fixture-model"}]}))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let gateway = |scheme: &str, allow_http| {
        HttpsModelGateway::with_profile_and_http_policy(
            &format!("{scheme}://{address}/v1"),
            "fixture",
            HttpsModelProtocol::OpenAiChat.profile(),
            HttpsCodecRegistry::builtins(),
            allow_http,
        )
    };

    assert!(gateway("http", false).is_err());
    assert!(gateway("https", true).unwrap().list_models().await.is_err());
    assert_eq!(hits.load(Ordering::Relaxed), 0);
    assert_eq!(
        gateway("http", true).unwrap().list_models().await.unwrap(),
        ["fixture-model"]
    );
    assert_eq!(hits.load(Ordering::Relaxed), 1);
    server.abort();
}

#[test]
fn model_directory_preserves_id_spelling_and_ignores_duplicates() {
    assert_eq!(
        decode_model_list(br#"{"object":"list","data":[{"id":"test/GLM","object":"model"},{"id":"test/glm"},{"id":"test/GLM"}]}"#, Some(HttpsModelProtocol::OpenAiChat), &[])
            .unwrap().into_iter().map(|model| model.id).collect::<Vec<_>>(),
        ["test/GLM", "test/glm"],
    );
    for body in [
        br#"{"data":[{"id":" "}]}"#.as_slice(),
        br#"{"data":[]}"#,
        br#"{"data":[{"id":"test/a\nb"}]}"#,
        br#"{"data":[{}]}"#,
        br#"{"error":{"message":"unavailable"}}"#,
    ] {
        assert_eq!(
            decode_model_list(body, Some(HttpsModelProtocol::OpenAiChat), &[])
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
    }
}

#[test]
fn discovery_only_filters_unambiguous_protocol_mismatches() {
    use HttpsModelProtocol::{OpenAiChat, OpenAiResponses};
    let body = br#"{"data":[
        {"id":"chat","supported_protocols":["chat"]},
        {"id":"resp","supported_protocols":["response"]},
        {"id":"alias","supported_protocols":["RESPONSES"]},
        {"id":"both","supported_protocols":["chat","response"]},
        {"id":"all","supported_protocols":["chat","response","anthropic"]},
        {"id":"two","supported_protocols":["chat","anthropic"]},
        {"id":"other","supported_protocols":["anthropic"]},
        {"id":"both","supported_protocols":["chat"]}
    ]}"#;
    let ids = |protocol| {
        decode_model_list(body, protocol, &[])
            .unwrap()
            .into_iter()
            .map(|model| model.id)
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(Some(OpenAiChat)), ["chat", "both", "all", "two"]);
    assert_eq!(ids(Some(OpenAiResponses)), ["resp", "alias", "both", "all"]);
    assert_eq!(ids(None).len(), 7);
}

#[test]
fn missing_or_unrecognized_protocol_metadata_preserves_discovery() {
    let body = br#"{"data":[
        {"id":"missing"}, {"id":"null","supported_protocols":null},
        {"id":"empty","supported_protocols":[]},
        {"id":"future","supported_protocols":["unknown"]},
        {"id":"mixed","supported_protocols":["chat", "future"]},
        {"id":"bad","supported_protocols":["response",42]},
        {"id":"wrong","supported_protocols":"chat"}
    ]}"#;
    for protocol in [
        HttpsModelProtocol::OpenAiChat,
        HttpsModelProtocol::OpenAiResponses,
    ] {
        assert_eq!(
            decode_model_list(body, Some(protocol), &[]).unwrap().len(),
            7
        );
    }
}

#[test]
fn model_directory_only_uses_unambiguous_chat_parameter_metadata() {
    let body = br#"{"data":[
        {"id":"openai","supported_parameters":["reasoning_effort"]},
        {"id":"qwen","supported_parameters":["enable_thinking"]},
        {"id":"object","supported_parameters":["thinking"]},
        {"id":"ambiguous","supported_parameters":["enable_thinking","reasoning_effort"]},
        {"id":"plain"},
        {"id":"unrecognized","supported_parameters":"reasoning_effort"}
    ]}"#;
    let formats = |protocol| {
        decode_model_list(body, Some(protocol), &[])
            .unwrap()
            .into_iter()
            .map(|entry| entry.thinking_format)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        formats(HttpsModelProtocol::OpenAiChat),
        [
            Some(ThinkingFormat::OpenAi),
            Some(ThinkingFormat::Qwen),
            None,
            None,
            None,
            None,
        ]
    );
    assert_eq!(formats(HttpsModelProtocol::OpenAiResponses), [None; 6]);
}

#[tokio::test]
async fn chat_thinking_controls_follow_the_endpoint_and_explicit_override() {
    use model_providers_contracts::model_defaults::ReasoningEffort;

    const DEEPSEEK: &str = "https://api.deepseek.com/chat/completions";
    const OPENAI: &str = "https://api.openai.com/v1/chat/completions";
    const QWEN: &str = "https://dashscope.aliyuncs.com/compatible-mode/v1/chat/completions";
    let messages = [KernelMessage::User("Hello".into())];
    let request = KernelModelRequest {
        messages: &messages,
        remaining_tokens: 80,
        remaining_cost_micros: 0,
    };
    let context = CallContext::new(
        "test".into(),
        "test".into(),
        Instant::now() + Duration::from_secs(10),
        "test".into(),
    );
    let high = Some(ReasoningEffort::High);
    let on = Some(true);
    let off = Some(false);
    for (endpoint, model, format, enabled, effort, supports_none, expected) in [
        (
            DEEPSEEK,
            "deepseek-flash",
            None,
            None,
            None,
            None,
            Ok(json!({})),
        ),
        (
            DEEPSEEK,
            "deepseek-flash",
            None,
            None,
            high,
            None,
            Ok(json!({"thinking":{"type":"enabled"},"reasoning_effort":"high"})),
        ),
        (
            DEEPSEEK,
            "deepseek-flash",
            None,
            off,
            None,
            None,
            Ok(json!({"thinking":{"type":"disabled"}})),
        ),
        (
            OPENAI,
            "gpt-5.4",
            None,
            None,
            high,
            None,
            Ok(json!({"reasoning_effort":"high"})),
        ),
        (
            OPENAI,
            "gpt-5.4",
            None,
            off,
            None,
            None,
            Ok(json!({"reasoning_effort":"none"})),
        ),
        (
            OPENAI,
            "o3",
            None,
            off,
            None,
            None,
            Err("unsupported_thinking_control"),
        ),
        (
            OPENAI,
            "gpt-5.4",
            None,
            on,
            None,
            None,
            Err("reasoning_effort_required"),
        ),
        (
            OPENAI,
            "gpt-4.1",
            None,
            None,
            high,
            None,
            Err("unknown_thinking_format"),
        ),
        (
            QWEN,
            "qwen3.5-plus",
            None,
            on,
            None,
            None,
            Ok(json!({"enable_thinking":true})),
        ),
        (
            QWEN,
            "qwen3.5-plus",
            None,
            off,
            None,
            None,
            Ok(json!({"enable_thinking":false})),
        ),
        (
            QWEN,
            "qwen3.5-plus",
            None,
            None,
            high,
            None,
            Err("unsupported_thinking_control"),
        ),
        (
            ENDPOINT,
            "deepseek-flash",
            None,
            None,
            None,
            None,
            Ok(json!({})),
        ),
        (
            ENDPOINT,
            "deepseek-flash",
            None,
            on,
            None,
            None,
            Err("unknown_thinking_format"),
        ),
        (
            ENDPOINT,
            "gpt-5.4",
            Some(ThinkingFormat::OpenAi),
            off,
            None,
            Some(true),
            Ok(json!({"reasoning_effort":"none"})),
        ),
        (
            DEEPSEEK,
            "deepseek-flash",
            Some(ThinkingFormat::Qwen),
            off,
            None,
            None,
            Ok(json!({"enable_thinking":false})),
        ),
        (
            "https://api.deepseek.com:8443/chat/completions",
            "deepseek-flash",
            None,
            on,
            None,
            None,
            Err("unknown_thinking_format"),
        ),
    ] {
        let provider = HttpsModelProvider::new(endpoint, model.into(), "fixture")
            .unwrap()
            .with_model_defaults(
                ModelDefaults {
                    enable_thinking: enabled,
                    reasoning_effort: effort,
                    thinking_format: format,
                    reasoning_effort_none: supports_none,
                    ..ModelDefaults::default()
                },
                None,
            )
            .unwrap();
        let encoded = provider.encode_call(
            provider.codec.codec.as_ref(),
            &request,
            &context,
            ResponseFormat::Json,
        );
        match expected {
            Ok(expected) => {
                let body: Value = serde_json::from_slice(&encoded.unwrap().body).unwrap();
                for field in ["thinking", "reasoning_effort", "enable_thinking"] {
                    assert_eq!(
                        body.get(field),
                        expected.get(field),
                        "{endpoint}/{model}: {field}"
                    );
                }
            }
            Err(code) => assert_eq!(encoded.err().unwrap().error_code.as_deref(), Some(code)),
        }
    }
}

#[tokio::test]
async fn each_https_route_encodes_its_endpoint_model_and_credential() {
    let prompt = "line\n".repeat(60_000);
    let messages = [KernelMessage::User(prompt.clone())];
    let request = KernelModelRequest {
        messages: &messages,
        remaining_tokens: 40,
        remaining_cost_micros: 0,
    };
    for (endpoint, model, token, disable_thinking) in [
        (
            "https://api.deepseek.com/chat/completions",
            "deepseek-flash",
            "deepseek-test-token",
            true,
        ),
        (ENDPOINT, "glm-4.7-flash", "glm-test-token", false),
    ] {
        let mut provider = HttpsModelProvider::new(endpoint, model.into(), token).unwrap();
        if disable_thinking {
            provider = provider.with_thinking_disabled();
        }
        for (format, accept, streaming) in [
            (ResponseFormat::Json, "application/json", false),
            (ResponseFormat::EventStream, "text/event-stream", true),
        ] {
            let outgoing = provider.request(&request, format).unwrap();
            assert_eq!(outgoing.uri(), &parse_endpoint(endpoint).unwrap());
            assert_eq!(outgoing.headers()[header::ACCEPT], accept);
            let header = &outgoing.headers()[header::AUTHORIZATION];
            assert_eq!(header.to_str().unwrap(), format!("Bearer {token}"));
            assert!(header.is_sensitive());
            let body = outgoing.into_body().collect().await.unwrap().to_bytes();
            let body: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(body["model"], model);
            assert_eq!(
                body["messages"][0]["content"].as_str(),
                Some(prompt.as_str())
            );
            assert_eq!(body["max_tokens"], 40);
            assert_eq!(body["stream"], streaming);
            assert!(body.get("tools").is_none());
            if disable_thinking {
                assert_eq!(body["thinking"], json!({"type": "disabled"}));
            } else {
                assert!(body.get("thinking").is_none());
            }
        }
    }
}

#[tokio::test]
async fn streaming_adapter_preserves_preexisting_https_turn_bindings() {
    let deepseek = HttpsModelProvider::new(
        "https://api.deepseek.com/chat/completions",
        "deepseek-flash".into(),
        "deepseek-test-token",
    )
    .unwrap()
    .with_thinking_disabled();
    let glm = HttpsModelProvider::new(
        "https://open.bigmodel.cn/api/paas/v4/chat/completions",
        "glm-4.7".into(),
        "glm-test-token",
    )
    .unwrap();

    // 取自流式改造前 SQLite 里已经接纳的两个 Turn。
    for (provider, expected) in [
        (
            deepseek,
            [
                0x19, 0xa5, 0xd7, 0x98, 0xaa, 0x63, 0xa5, 0x63, 0x72, 0xdf, 0x59, 0x2b, 0x1c, 0xb0,
                0x53, 0x0e, 0xfa, 0x6d, 0xbb, 0x50, 0x3a, 0x24, 0x7d, 0x57, 0x48, 0x60, 0xaf, 0x82,
                0xb2, 0x90, 0x97, 0xfa,
            ],
        ),
        (
            glm,
            [
                0xc8, 0x8b, 0x09, 0x42, 0x31, 0x84, 0xbb, 0x89, 0x5e, 0xfc, 0xf7, 0x06, 0x6a, 0xe9,
                0x8a, 0x70, 0xae, 0xe2, 0x43, 0xf3, 0x5a, 0x5c, 0x00, 0x73, 0x88, 0x41, 0x3a, 0xad,
                0xbc, 0x39, 0x94, 0x18,
            ],
        ),
    ] {
        let registered = core_contracts::ModelAdapter::identity(&provider);
        assert!(registered.pins_dispatch_configuration);
        for identity in [
            KernelModelProvider::approval_provider_identity(&provider),
            registered.approval,
            registered.text,
        ] {
            let identity = identity.unwrap();
            assert_eq!(identity.plugin_id, "codeagent.provider.https-text");
            assert_eq!(identity.plugin_version, "0.1.0");
            assert_eq!(identity.config_digest, expected);
        }
    }
}

#[tokio::test]
async fn route_pin_excludes_tokens_but_covers_model_endpoint_and_request_options() {
    let provider = |endpoint, model: &str, token| {
        HttpsModelProvider::new(endpoint, model.into(), token).unwrap()
    };
    let original = provider(ENDPOINT, "model", "original-test-token");
    assert!(original.pins_dispatch_configuration());
    let digest = original.approval_provider_identity().unwrap().config_digest;
    assert_eq!(
        digest,
        provider(ENDPOINT, "model", "rotated-test-token")
            .approval_provider_identity()
            .unwrap()
            .config_digest
    );
    for changed in [
        provider(ENDPOINT, "other", "original-test-token"),
        provider(
            "https://other.example.test/chat/completions",
            "model",
            "original-test-token",
        ),
        original.with_thinking_disabled(),
    ] {
        assert_ne!(
            digest,
            changed.approval_provider_identity().unwrap().config_digest
        );
    }
}

#[tokio::test]
async fn expired_call_returns_timeout_before_opening_a_connection() {
    let provider = HttpsModelProvider::new(ENDPOINT, "model".into(), "test-token").unwrap();
    let messages = [KernelMessage::User("hello".into())];
    let request = KernelModelRequest {
        messages: &messages,
        remaining_tokens: 40,
        remaining_cost_micros: 0,
    };
    let context = CallContext::new(
        "test".into(),
        "test".into(),
        Instant::now() - Duration::from_secs(1),
        "test".into(),
    );
    assert_eq!(
        provider
            .complete(request, context)
            .await
            .unwrap_err()
            .category,
        ErrorCategory::Timeout
    );
}

#[tokio::test]
async fn responses_gateway_preserves_api_prefix_and_selects_wire_format() {
    let gateway = HttpsModelGateway::with_protocol(
        "https://models.example.test:9443/api/v1/",
        "gateway-test",
        HttpsModelProtocol::OpenAiResponses,
    )
    .unwrap();
    let provider = gateway.model("gateway/model".into()).unwrap();
    assert_eq!(
        provider.endpoint,
        "https://models.example.test:9443/api/v1/responses"
    );
    assert_eq!(
        gateway.list_request().unwrap().uri(),
        "https://models.example.test:9443/api/v1/models"
    );
    let prompt = "line\n".repeat(60_000);
    let messages = [
        KernelMessage::System("system".into()),
        KernelMessage::User(prompt.clone()),
    ];
    let request = KernelModelRequest {
        messages: &messages,
        remaining_tokens: 40,
        remaining_cost_micros: 0,
    };
    for (format, accept, streaming) in [
        (ResponseFormat::Json, JSON, false),
        (ResponseFormat::EventStream, EVENT_STREAM, true),
    ] {
        let outgoing = provider.request(&request, format).unwrap();
        assert_eq!(outgoing.method(), http::Method::POST);
        assert_eq!(outgoing.uri(), &provider.endpoint);
        assert_eq!(outgoing.headers()[header::ACCEPT], accept);
        assert!(outgoing.headers()[header::AUTHORIZATION].is_sensitive());
        let body = outgoing.into_body().collect().await.unwrap().to_bytes();
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["instructions"], "system");
        assert_eq!(body["input"][0]["content"].as_str(), Some(prompt.as_str()));
        assert_eq!(body["model"], "gateway/model");
        assert_eq!(body["max_output_tokens"], 40);
        assert_eq!(body["stream"], streaming);
        assert!(body.get("stream_options").is_none());
    }
    let mut non_streaming = gateway.model("gateway/model".into()).unwrap();
    non_streaming.format = ResponseFormat::Json;
    assert_ne!(
        provider.provider_identity().config_digest,
        non_streaming.provider_identity().config_digest
    );
}

#[tokio::test]
async fn gateway_uses_the_registered_codec_and_keeps_its_resolved_binding() {
    let codecs = HttpsCodecRegistry::default();
    let profile = "gateway-responses";
    let base = "https://models.example.test/v1";
    let missing = HttpsModelGateway::with_profile(base, "gateway-test", profile, &codecs);
    assert!(matches!(missing, Err(err) if err.to_string() == "PROTOCOL_PROFILE_UNREGISTERED"));

    let registration = codecs
        .register_codec(profile, HttpsModelProtocol::OpenAiResponses)
        .unwrap();
    assert!(matches!(
        codecs.register_codec(profile, HttpsModelProtocol::OpenAiChat),
        Err(HttpsCodecRegistrationError::DuplicateRoute)
    ));
    let gateway = HttpsModelGateway::with_profile(base, "gateway-test", profile, &codecs).unwrap();
    drop(registration);
    assert!(!codecs.contains(profile));

    let provider = gateway.model("gateway/model".into()).unwrap();
    assert_eq!(provider.protocol_profile(), Some(profile));
    let messages = [KernelMessage::User("hello".into())];
    let request = KernelModelRequest {
        messages: &messages,
        remaining_tokens: u64::MAX,
        remaining_cost_micros: 0,
    };
    let wire_request = provider.request(&request, ResponseFormat::Json).unwrap();
    assert_eq!(
        wire_request.uri(),
        "https://models.example.test/v1/responses"
    );
    let body = wire_request.into_body().collect().await.unwrap().to_bytes();
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert!(body.get("input").is_some());
    assert!(body.get("max_output_tokens").is_none());

    let chat_provider = HttpsModelGateway::new(base, "gateway-test")
        .unwrap()
        .model("gateway/model".into())
        .unwrap();
    let wire_request = chat_provider
        .request(&request, ResponseFormat::Json)
        .unwrap();
    assert_eq!(
        wire_request.uri(),
        "https://models.example.test/v1/chat/completions"
    );
    let body = wire_request.into_body().collect().await.unwrap().to_bytes();
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert!(body.get("messages").is_some());
    assert!(body.get("max_tokens").is_none());
}

#[tokio::test]
async fn responses_adapter_uses_real_http_parser_and_never_retries_transport_failures() {
    use axum::{Json, Router, body::Body, http::Response, routing::post};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::net::TcpListener;

    let calls = Arc::new(AtomicUsize::new(0));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let count = calls.clone();
    let router = Router::new().route("/api/v1/responses", post(move |headers: HeaderMap, Json(request): Json<Value>| {
        let count = count.clone();
        async move {
            count.fetch_add(1, Ordering::SeqCst);
            assert_eq!(headers[header::AUTHORIZATION], "Bearer gateway-test");
            let model = request["model"].as_str().unwrap();
            if model == "rate-limited" {
                return Response::builder()
                    .status(StatusCode::TOO_MANY_REQUESTS)
                    .header(header::RETRY_AFTER, "3")
                    .header(header::CONTENT_TYPE, JSON)
                    .body(Body::from(r#"{"error":{"code":"rate_limit_exceeded"}}"#)).unwrap();
            }
            if model == "embedded-failure" {
                let response = Response::builder().status(StatusCode::OK);
                return if request["stream"] == true {
                    response.header(header::CONTENT_TYPE, EVENT_STREAM)
                        .body(Body::from("data: {\"type\":\"error\",\"code\":\"rate_limit_exceeded\"}\n\n")).unwrap()
                } else {
                    response.header(header::CONTENT_TYPE, JSON)
                        .body(Body::from(r#"{"error":{"code":"rate_limit_exceeded"}}"#)).unwrap()
                };
            }
            assert_eq!(request["temperature"], 0.3);
            assert_eq!(request["top_p"], 0.8);
            assert_eq!(request["max_output_tokens"], 20);
            assert_eq!(request["reasoning"]["effort"], "none");
            let terminal = json!({
                "id":"response-hello", "model":model, "status":"completed",
                "output":[{"type":"message","id":"msg","role":"assistant","content":[{"type":"output_text","text":"Hello"}]}],
                "usage":{"input_tokens":6,"output_tokens":2,"total_tokens":8,
                    "cache_creation_input_tokens":3}
            });
            let response = Response::builder().status(StatusCode::OK);
            if request["stream"] == true {
                assert_eq!(headers[header::ACCEPT], EVENT_STREAM);
                let delta = json!({"type":"response.output_text.delta","output_index":0,"content_index":0,"item_id":"msg","delta":"Hello"});
                let finish = json!({"type":"response.completed","response":terminal});
                response.header(header::CONTENT_TYPE, EVENT_STREAM)
                    .body(Body::from(format!("data: {delta}\n\ndata: {finish}\n\n"))).unwrap()
            } else {
                assert_eq!(headers[header::ACCEPT], JSON);
                response.header(header::CONTENT_TYPE, JSON).body(Body::from(terminal.to_string())).unwrap()
            }
        }
    }));
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let gateway = HttpsModelGateway::with_profile_and_http_policy(
        &format!("http://{address}/api/v1"),
        "gateway-test",
        HttpsModelProtocol::OpenAiResponses.profile(),
        HttpsCodecRegistry::builtins(),
        true,
    )
    .unwrap();
    let messages = [KernelMessage::User("hello".into())];
    let request = || KernelModelRequest {
        messages: &messages,
        remaining_tokens: 40,
        remaining_cost_micros: 0,
    };
    let context = || {
        CallContext::new(
            "request".into(),
            "trace".into(),
            Instant::now() + Duration::from_secs(5),
            "owner".into(),
        )
    };
    let defaults = ModelDefaults {
        temperature: Some(0.3),
        top_p: Some(0.8),
        max_output_tokens: Some(20),
        enable_thinking: Some(false),
        ..ModelDefaults::default()
    };
    let model = gateway
        .model("model".into())
        .unwrap()
        .with_model_defaults(defaults.clone(), None)
        .unwrap();
    let observation = agent_model_inference_support::observation::ObserveWire::default();
    let chunks: Vec<_> = observation
        .scope(ModelAdapter::stream(&model, request(), context()).collect())
        .await;
    let wire = observation.snapshot();
    assert_eq!(wire.model.as_deref(), Some("model"));
    assert_eq!(wire.enable_thinking, Some(false));
    assert!(wire.first_token.is_some());
    assert_eq!(wire.stop_reason, Some("completed"));
    assert_eq!(wire.cache_create, Some(3));
    assert!(
        chunks
            .iter()
            .any(|chunk| matches!(chunk, ModelChunk::TextDelta { text, .. } if text == "Hello"))
    );
    assert!(
        matches!(chunks.last(), Some(ModelChunk::Finish(Ok(reply))) if reply.usage.output_tokens == 2)
    );
    let limited = gateway.model("rate-limited".into()).unwrap();
    let mut limited_context = context();
    let retry_after = limited_context.capture_model_retry_after();
    let observed_error = Arc::new(AtomicUsize::new(0));
    let capture = observed_error.clone();
    let failures: Vec<_> = cac_llm_contracts::request_log::with_attempt_observer(
        Arc::new(move |event| {
            if let cac_llm_contracts::request_log::AttemptEvent::HttpStatus(status) = event {
                assert_eq!(status, 429);
                assert_eq!(capture.fetch_add(1, Ordering::SeqCst), 0);
            }
            if let cac_llm_contracts::request_log::AttemptEvent::HttpError(status, body) = event {
                assert_eq!(capture.load(Ordering::SeqCst), 1);
                assert_eq!(status, 429);
                assert_eq!(
                    body.unwrap(),
                    br#"{"error":{"code":"rate_limit_exceeded"}}"#
                );
                capture.fetch_add(1, Ordering::SeqCst);
            }
        }),
        ModelAdapter::stream(&limited, request(), limited_context).collect(),
    )
    .await;
    assert_eq!(observed_error.load(Ordering::SeqCst), 2);
    assert!(matches!(
        failures.as_slice(),
        [ModelChunk::Finish(Err(failure))]
            if failure.public_code() == "rate_limited" && failure.upstream_status() == Some(429)
    ));
    assert_eq!(retry_after.get(), Some(&Duration::from_secs(3)));
    let embedded = gateway.model("embedded-failure".into()).unwrap();
    let stream_failure: Vec<_> = ModelAdapter::stream(&embedded, request(), context())
        .collect()
        .await;
    let [ModelChunk::Finish(Err(failure))] = stream_failure.as_slice() else {
        panic!("expected one normalized terminal for the embedded SSE failure");
    };
    let public = failure.to_public_error();
    assert_eq!(public.status, Some(200));
    assert_eq!(public.code, "rate_limited");
    let nonstream = KernelModelProvider::complete(&embedded, request(), context())
        .await
        .unwrap_err()
        .to_public_error();
    assert_eq!(public, nonstream);

    let mut model = gateway
        .model("model".into())
        .unwrap()
        .with_model_defaults(defaults, None)
        .unwrap();
    model.format = ResponseFormat::Json;
    let chunks: Vec<_> = ModelAdapter::stream(&model, request(), context())
        .collect()
        .await;
    assert!(matches!(chunks.as_slice(), [
        ModelChunk::BlockCompleted { .. },
        ModelChunk::Finish(Ok(reply)),
    ] if matches!(&reply.action, core_contracts::ModelAction::Final(text) if text == "Hello") && reply.usage.output_tokens == 2));
    assert_eq!(calls.load(Ordering::SeqCst), 5);
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn native_codec_receives_https_frames_and_normalizes_failed_statuses() {
    use model_access_contracts::inference as api;

    const RECEIPT: api::ModelUsage = api::ModelUsage {
        input_tokens: 1,
        output_tokens: 2,
        cached_input_tokens: 0,
        cost_micros: 0,
    };
    const FINAL_RECEIPT: api::ModelUsage = api::ModelUsage {
        output_tokens: 3,
        ..RECEIPT
    };

    struct FixtureCodec(api::ProtocolProfile);

    impl api::ProtocolCodec for FixtureCodec {
        fn profile(&self) -> &api::ProtocolProfile {
            &self.0
        }

        fn protocol_features(&self) -> api::ProtocolFeatures {
            api::ProtocolFeatures::default()
        }

        fn encode(
            &self,
            call: &api::AdapterCall,
            context: &api::EncodeContext,
        ) -> Result<api::EncodedRequest, api::CallFailure> {
            assert!(
                matches!(&call.messages[0].content, api::MessageContent::Text(text) if text == "hello")
            );
            assert_eq!(context.controls.temperature, Some(0.25));
            assert_eq!(context.controls.top_p, Some(0.75));
            assert!(call.tools.is_empty());
            let body = json!({ "target": context.model });
            Ok(api::EncodedRequest {
                method: api::HttpMethod::Post,
                endpoint: api::Endpoint {
                    path: "inference".into(),
                    query: None,
                },
                headers: vec![
                    ("content-type".into(), "application/json".into()),
                    ("x-provider-tenant".into(), "codec-default".into()),
                ],
                body: serde_json::to_vec(&body).unwrap(),
                streaming: true,
                applied: Vec::new(),
                degraded: Vec::new(),
                queue_eligible: false,
            })
        }

        fn decode(
            &self,
            frames: api::FrameStream,
            _: &api::DecodeContext,
        ) -> api::AdapterChunkStream {
            Box::pin(frames.frames.map(|frame| {
                let frame = frame.ok().unwrap();
                let event = frame.event.as_deref();
                match event {
                    Some("usage") => return Ok(api::Chunk::Usage(RECEIPT)),
                    Some("failed") => {
                        let mut failure = api::CallFailure::from(ErrorCategory::Unavailable);
                        if frame.data == b"final_receipt" {
                            failure.usage = Some(FINAL_RECEIPT);
                        }
                        return Ok(api::Chunk::Finish(Err(failure)));
                    }
                    Some("decode_error") => {
                        return Err(api::AttemptFailure {
                            terminal: ErrorCategory::Unavailable.into(),
                            advice: api::RetryAdvice::default(),
                        });
                    }
                    Some("tool_block" | "tool_finish") => {
                        let block = api::ContentBlock::ToolUse {
                            id: "unexpected-call".into(),
                            name: "uppercase".into(),
                            input: json!({"text": "hello"}),
                            caller: None,
                            cache_control: None,
                        };
                        return Ok(if event == Some("tool_block") {
                            api::Chunk::BlockCompleted {
                                block_index: 0,
                                block,
                            }
                        } else {
                            api::Chunk::Finish(Ok(api::ModelReply {
                                message_id: None,
                                content: vec![block],
                                usage: RECEIPT,
                                finish: api::StopReason::ToolUse,
                            }))
                        });
                    }
                    _ => {}
                }
                assert_eq!(frame.event.as_deref(), Some("answer"));
                let text = String::from_utf8(frame.data).unwrap();
                Ok(api::Chunk::Finish(Ok(api::ModelReply {
                    message_id: None,
                    content: vec![api::ContentBlock::Text {
                        text,
                        citations: None,
                        cache_control: None,
                    }],
                    usage: RECEIPT,
                    finish: api::StopReason::EndTurn,
                })))
            }))
        }

        fn normalize_error(&self, raw: api::RawUpstreamError) -> api::AttemptFailure {
            assert_eq!(raw.status_code, Some(503));
            assert_eq!(raw.body.as_deref(), Some(b"fixture failure".as_slice()));
            api::AttemptFailure {
                terminal: ErrorCategory::Validation.into(),
                advice: api::RetryAdvice::default(),
            }
        }
    }

    use axum::{Router, response::IntoResponse, routing::post};
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let address = listener.local_addr().unwrap();
    let router = Router::new().route(
        "/api/v1/inference",
        post(
            |headers: HeaderMap, axum::Json(body): axum::Json<Value>| async move {
                assert_eq!(headers[header::AUTHORIZATION], "Bearer gateway-test");
                assert_eq!(headers[header::ACCEPT], EVENT_STREAM);
                assert_eq!(headers["x-provider-tenant"], "fixture-tenant");
                assert_eq!(headers.get_all("x-provider-tenant").iter().count(), 1);
                if body["target"] == "blocked" {
                    return (StatusCode::SERVICE_UNAVAILABLE, "fixture failure").into_response();
                }
                if body["target"] == "large_stream" {
                    let frames = (0..8000)
                        .map(|_| format!(": {}\n\n", "x".repeat(192)))
                        .chain(std::iter::once(
                            "event: answer\ndata: fixture output\n\n".to_owned(),
                        ));
                    let body = axum::body::Body::from_stream(stream::iter(
                        frames.map(Ok::<_, std::convert::Infallible>),
                    ));
                    return ([(header::CONTENT_TYPE, EVENT_STREAM)], body).into_response();
                }
                let event_stream = match body["target"].as_str().unwrap() {
                    "truncated" => "event: usage\ndata: receipt\n\n",
                    "failed" => "event: usage\ndata: receipt\n\nevent: failed\ndata: failed\n\n",
                    "final_receipt" => {
                        "event: usage\ndata: receipt\n\nevent: failed\ndata: final_receipt\n\n"
                    }
                    "decode_error" => {
                        "event: usage\ndata: receipt\n\nevent: decode_error\ndata: failed\n\n"
                    }
                    "tool_block" => {
                        "event: usage\ndata: receipt\n\nevent: tool_block\ndata: unexpected\n\n"
                    }
                    "tool_finish" => {
                        "event: usage\ndata: receipt\n\nevent: tool_finish\ndata: unexpected\n\n"
                    }
                    _ => "event: answer\ndata: fixture output\n\n",
                };
                ([(header::CONTENT_TYPE, EVENT_STREAM)], event_stream).into_response()
            },
        ),
    );
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let profile = api::ProtocolProfile::named("fixture-native");
    let codec: Arc<dyn api::ProtocolCodec> = Arc::new(FixtureCodec(profile.clone()));
    let codecs = HttpsCodecRegistry::default();
    let registration = codecs
        .register_native(profile.clone(), codec.clone())
        .unwrap();
    assert!(matches!(
        codecs.register_native(profile.clone(), codec),
        Err(api::CoreError::DuplicateRoute)
    ));

    let gateway = HttpsModelGateway::with_profile_and_http_policy(
        &format!("http://{address}/api/v1"),
        "gateway-test",
        &profile.name,
        &codecs,
        true,
    )
    .unwrap()
    .with_request_options(
        &BTreeMap::from([("X-Provider-Tenant".into(), "fixture-tenant".into())]),
        Some(0.25),
        Some(0.75),
    )
    .unwrap();
    let messages = [KernelMessage::User("hello".into())];
    for model in [
        "allowed",
        "large_stream",
        "blocked",
        "truncated",
        "failed",
        "final_receipt",
        "decode_error",
        "tool_block",
        "tool_finish",
    ] {
        let provider = gateway.model(model.into()).unwrap();
        let request = KernelModelRequest {
            messages: &messages,
            remaining_tokens: 40,
            remaining_cost_micros: 0,
        };
        let mut context = CallContext::new(
            "request".into(),
            "trace".into(),
            Instant::now() + Duration::from_secs(5),
            "owner".into(),
        );
        context.set_model_route_check(|| true);
        let chunks: Vec<_> = ModelAdapter::stream(&provider, request, context)
            .collect()
            .await;
        match model {
            "allowed" | "large_stream" => assert!(
                matches!(chunks.as_slice(), [ModelChunk::Finish(Ok(reply))]
                if matches!(&reply.action, core_contracts::ModelAction::Final(text) if text == "fixture output")),
                "{chunks:?}"
            ),
            "blocked" => assert!(
                matches!(chunks.as_slice(), [ModelChunk::Finish(Err(failure))]
                if failure.category == ErrorCategory::Validation && failure.upstream_status() == Some(503))
            ),
            _ => {
                let [ModelChunk::Finish(Err(failure))] = chunks.as_slice() else {
                    panic!("expected a terminal failure for {model}, got {chunks:?}");
                };
                let expected = if model == "final_receipt" {
                    FINAL_RECEIPT
                } else {
                    RECEIPT
                };
                assert_eq!(failure.usage, Some(expected), "{model}");
                assert_eq!(failure.upstream_status(), Some(200), "{model}");
                if model == "truncated" {
                    assert_eq!(failure.public_code(), "internal_stream_ended");
                } else if matches!(model, "tool_block" | "tool_finish") {
                    assert_eq!(failure.category, ErrorCategory::Validation, "{model}");
                }
            }
        }
    }
    let provider = gateway.model("retired".into()).unwrap();
    drop(registration);
    assert!(!provider.is_active());
    server.abort();
    let _ = server.await;
}

#[test]
fn retry_after_accepts_delay_seconds_and_http_dates() {
    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let mut headers = HeaderMap::new();
    headers.insert(header::RETRY_AFTER, "3".parse().unwrap());
    assert_eq!(retry_after(&headers, now), Some(Duration::from_secs(3)));
    let date = httpdate::fmt_http_date(now + Duration::from_secs(12));
    headers.insert(header::RETRY_AFTER, date.parse().unwrap());
    assert_eq!(retry_after(&headers, now), Some(Duration::from_secs(12)));
    headers.append(header::RETRY_AFTER, "1".parse().unwrap());
    assert_eq!(retry_after(&headers, now), None);
    headers.insert(header::RETRY_AFTER, "+10".parse().unwrap());
    assert_eq!(retry_after(&headers, now), None);
}

#[test]
fn http_failure_normalization_preserves_status_and_only_recognized_details() {
    for (status, raw, code, suggested) in [
        (
            StatusCode::PAYMENT_REQUIRED,
            b"".as_slice(),
            "quota_exhausted",
            429,
        ),
        (
            StatusCode::TOO_MANY_REQUESTS,
            br#"{"error":{"type":"insufficient_quota","code":"billing_limit_reached"}}"#,
            "quota_exhausted",
            429,
        ),
        (
            StatusCode::TOO_MANY_REQUESTS,
            br#"{"code":42,"message":"Account credits exhausted"}"#,
            "quota_exhausted",
            429,
        ),
        (
            StatusCode::SERVICE_UNAVAILABLE,
            br#"{"error":{"message":"You exceeded your current quota"}} "#,
            "quota_exhausted",
            429,
        ),
        (
            StatusCode::TOO_MANY_REQUESTS,
            br#"{"error":{"message":"Request rate limit reached"}}"#,
            "rate_limited",
            429,
        ),
        (
            StatusCode::TOO_MANY_REQUESTS,
            br#"{"error":{"type":"permission_error","message":"Account credits exhausted"}}"#,
            "permission_denied",
            403,
        ),
        (
            StatusCode::FORBIDDEN,
            br#"{"error":{"code":"insufficient_quota"}}"#,
            "permission_denied",
            403,
        ),
        (
            StatusCode::PAYLOAD_TOO_LARGE,
            br#"{"error":{"code":"context_length_exceeded"}}"#.as_slice(),
            "context_window_exceeded",
            413,
        ),
        (
            StatusCode::PAYLOAD_TOO_LARGE,
            br#"{"error":{"code":"other","message":"withheld"}}"#,
            "request_payload_too_large",
            413,
        ),
        (
            StatusCode::TOO_MANY_REQUESTS,
            br#"{"error":{"code":"insufficient_quota"}}"#,
            "quota_exhausted",
            429,
        ),
        (
            StatusCode::TOO_MANY_REQUESTS,
            br#"{"error":{"code":"vendor.429"}}"#,
            "rate_limited",
            429,
        ),
        (
            StatusCode::UNAUTHORIZED,
            br#"{"error":{"code":"invalid_api_key"}}"#,
            "auth_expired",
            401,
        ),
        (
            StatusCode::UNAUTHORIZED,
            br#"{"error":{"code":"server_overloaded"}}"#,
            "permission_denied",
            403,
        ),
    ] {
        let failure = normalize_http_failure(status, Some(raw));
        let public = failure.to_public_error();
        assert_eq!(public.status, Some(status.as_u16()));
        assert_eq!(public.code, code);
        assert_eq!(failure.public_http_status(), suggested);
        let output = serde_json::to_string(&public).unwrap();
        assert!(!output.contains("withheld") && !output.contains("vendor.429"));
    }
    let failure = connection_failure(&io::Error::new(
        io::ErrorKind::ConnectionRefused,
        "withheld",
    ));
    assert_eq!(failure.to_public_error().code, "network");
    assert!(failure.upstream_status().is_none());
}

#[tokio::test(start_paused = true)]
async fn stream_idle_deadline_resets_on_body_chunks_across_codecs() {
    const CHAT_HEADER: &str = "data: {\"id\":\"message\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\"}}]}\n\n";
    const CHAT_REASONING: &str =
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"reasoning_content\":\"thinking\"}}]}\n\n";
    const CHAT_TEXT: &str =
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Hello\"}}]}\n\n";
    const CHAT_TERMINAL: &str = concat!(
        "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":1,\"completion_tokens\":1}}\n\n",
        "data: [DONE]\n\n",
    );
    const RESPONSES_HEADER: &str = "data: {\"type\":\"response.created\",\"response\":{\"id\":\"message\",\"model\":\"model\"}}\n\n";
    const RESPONSES_METADATA: &str = "data: {\"type\":\"response.in_progress\",\"response\":{\"id\":\"message\",\"status\":\"in_progress\"}}\n\n";
    const RESPONSES_TEXT: &str = "data: {\"type\":\"response.output_text.delta\",\"output_index\":0,\"content_index\":0,\"item_id\":\"part\",\"delta\":\"Hello\"}\n\n";
    const RESPONSES_TERMINAL: &str = concat!(
        "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"message\",\"status\":\"completed\",",
        "\"output\":[{\"type\":\"message\",\"id\":\"part\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"Hello\"}]}],",
        "\"usage\":{\"input_tokens\":1,\"output_tokens\":1}}}\n\n",
    );
    const HEARTBEAT: &str = ": heartbeat\n\n";
    let context = || {
        CallContext::new(
            "request".into(),
            "trace".into(),
            Instant::now() + Duration::from_secs(5),
            "owner".into(),
        )
    };
    let header_timeout = Duration::from_millis(35);
    let read_idle = Duration::from_millis(20);
    for (protocol, header, metadata, text, terminal) in [
        (
            HttpsModelProtocol::OpenAiChat,
            CHAT_HEADER,
            CHAT_REASONING,
            CHAT_TEXT,
            CHAT_TERMINAL,
        ),
        (
            HttpsModelProtocol::OpenAiResponses,
            RESPONSES_HEADER,
            RESPONSES_METADATA,
            RESPONSES_TEXT,
            RESPONSES_TERMINAL,
        ),
    ] {
        let profile = ProtocolProfile::named(protocol.profile());
        let codec = protocol.registered(profile, UsageMode::GatewayFinal);
        let decode = |frames| {
            let context = context();
            let decode = DecodeContext {
                streaming: true,
                capabilities: Arc::new(ModelCapabilities::default()),
                header: BlockHeader {
                    attempt_id: 0,
                    message_id: None,
                    model_request_id: None,
                    generation: None,
                    resolved_model_id: "model".into(),
                    resolved_model_name: None,
                    logical_model_id: None,
                    logical_model_name: None,
                },
                signal: context.cancellation_token.clone(),
                transport: Arc::new(crate::transport::HttpTransport {
                    debug: Default::default(),
                    client: https_client(),
                    base: None,
                    endpoint: ENDPOINT.parse().unwrap(),
                    bearer: parse_bearer("test").unwrap(),
                    request_options: Arc::default(),
                    context: context.clone(),
                    active: Arc::new(|| true),
                    require_current_route: false,
                    has_model_content: codec.has_model_content,
                    sent: std::sync::atomic::AtomicBool::new(false),
                    json_fallback: std::sync::atomic::AtomicBool::new(false),
                }),
            };
            codec.codec.decode(
                FrameStream {
                    status_code: Some(200),
                    frames: Box::pin(
                        body_frames(
                            timed_sse(frames),
                            context,
                            SseTimers::from_durations(header_timeout, read_idle),
                            codec.has_model_content,
                        )
                        .map(|item| {
                            item.map_err(|error| crate::transport::raw_stream_failure(error, 200))
                        }),
                    ),
                },
                &decode,
            )
        };
        let started = tokio::time::Instant::now();
        let timed_out = decode([
            (0, header),
            (10, HEARTBEAT),
            (10, metadata),
            (10, HEARTBEAT),
            (10, HEARTBEAT),
        ])
        .collect::<Vec<_>>()
        .await;
        assert!(
            matches!(timed_out.last(), Some(Ok(Chunk::Finish(Err(failure))))
            if failure.diagnostics().and_then(|d| d.cause) == Some(core_contracts::ModelFailureCause::StreamIdleTimeout))
        );
        let elapsed = started.elapsed();
        assert_eq!(elapsed, Duration::from_millis(40) + read_idle);

        let started = tokio::time::Instant::now();
        let completed = decode([
            (0, header),
            (10, HEARTBEAT),
            (10, HEARTBEAT),
            (10, text),
            (10, terminal),
        ])
        .collect::<Vec<_>>()
        .await;
        assert!(
            matches!(completed.last(), Some(Ok(Chunk::Finish(Ok(reply))))
            if matches!(reply.content.as_slice(), [model_access_contracts::inference::ContentBlock::Text { text, .. }] if text == "Hello"))
        );
        assert!(started.elapsed() > header_timeout);
        if protocol == HttpsModelProtocol::OpenAiChat {
            let thinking = "data: {\"choices\":[{\"index\":0,\"delta\":{\"reasoning_content\":\"plan\"}}]}\n\n";
            let completed = decode([
                (0, header),
                (10, thinking),
                (15, thinking),
                (15, text),
                (10, terminal),
            ])
            .collect::<Vec<_>>()
            .await;
            assert!(matches!(completed.last(), Some(Ok(Chunk::Finish(Ok(_))))));
            let stalled = decode([
                (0, header),
                (10, thinking),
                (30, text),
                (0, HEARTBEAT),
                (0, terminal),
            ])
            .collect::<Vec<_>>()
            .await;
            assert!(
                matches!(stalled.last(),Some(Ok(Chunk::Finish(Err(failure)))) if failure.to_public_error().code == "timeout")
            );
        }
    }
}

fn timed_sse<const N: usize>(
    frames: [(u64, &'static str); N],
) -> impl hyper::body::Body<Data = Bytes, Error = std::convert::Infallible> + Send + Unpin {
    use http_body_util::StreamBody;
    use hyper::body::Frame;

    let source = stream::iter(frames).then(|(milliseconds, frame)| async move {
        if milliseconds > 0 {
            tokio::time::sleep(Duration::from_millis(milliseconds)).await;
        }
        Ok(Frame::data(Bytes::from_static(frame.as_bytes())))
    });
    StreamBody::new(Box::pin(source.chain(stream::pending())))
}

#[test]
fn custom_output_budget_respects_environment_model_and_turn_caps() {
    let gateway = HttpsModelGateway::new("https://gateway.example/v1", "fixture-key").unwrap();
    for (configured, env, request, expected) in [
        (None, None, None, 32_000),
        (None, Some(48_000), None, 48_000),
        (Some(96_000), None, None, 96_000),
        (Some(48_000), Some(32_000), None, 32_000),
        (Some(8192), Some(64_000), None, 8192),
        (Some(8192), Some(4096), Some(8192), 4096),
        (None, None, Some(64_000), 64_000),
        (None, Some(4096), Some(64_000), 4096),
        (Some(48_000), Some(32_000), Some(128), 128),
    ] {
        let model = gateway
            .model("test-model".into())
            .unwrap()
            .with_model_defaults(ModelDefaults::default(), configured)
            .unwrap();
        let controls = RequestOverrides {
            max_output_tokens: request,
            ..Default::default()
        };
        assert_eq!(model.output_budget(&controls, u64::MAX, env), expected);
        assert_eq!(model.output_budget(&controls, 32, env), 32);
        assert_eq!(model.output_budget(&controls, 0, env), 0);
    }
}

#[test]
fn custom_model_always_encodes_an_output_budget_in_json_and_sse() {
    let messages = [KernelMessage::User("hello".to_owned())];
    let request = KernelModelRequest {
        messages: &messages,
        remaining_tokens: u64::MAX,
        remaining_cost_micros: 0,
    };
    for (protocol, field) in [
        (HttpsModelProtocol::OpenAiChat, "max_tokens"),
        (HttpsModelProtocol::OpenAiResponses, "max_output_tokens"),
    ] {
        let gateway =
            HttpsModelGateway::with_protocol("https://gateway.example/v1", "fixture-key", protocol)
                .unwrap();
        for (configured, expected) in [(None, 32_000), (Some(8192), 8192), (Some(48_000), 48_000)] {
            let model = gateway
                .model("test-model".into())
                .unwrap()
                .with_model_defaults(ModelDefaults::default(), configured)
                .unwrap();
            for format in [ResponseFormat::Json, ResponseFormat::EventStream] {
                let body: Value =
                    serde_json::from_slice(&model.encode(&request, format).unwrap()).unwrap();
                assert_eq!(body[field], expected);
                assert!(body.get("max_completion_tokens").is_none());
            }
        }
    }
}

#[tokio::test]
async fn model_defaults_follow_each_wire_protocol_and_yield_to_call_overrides() {
    use model_access_contracts::inference::CallControls;
    use model_providers_contracts::model_defaults::ReasoningEffort;

    let messages = [KernelMessage::User("hello".to_owned())];
    let request = KernelModelRequest {
        messages: &messages,
        remaining_tokens: 128,
        remaining_cost_micros: 0,
    };
    for (protocol, output_key) in [
        (HttpsModelProtocol::OpenAiChat, "max_completion_tokens"),
        (HttpsModelProtocol::OpenAiResponses, "max_output_tokens"),
    ] {
        let gateway =
            HttpsModelGateway::with_protocol("https://gateway.example/v1", "fixture-key", protocol)
                .unwrap();
        let model = gateway.model("test-model".into()).unwrap();
        let old_identity = model.provider_identity();
        let model = model
            .with_model_defaults(
                ModelDefaults {
                    temperature: Some(0.3),
                    top_p: Some(0.8),
                    max_output_tokens: Some(64),
                    ..ModelDefaults::default()
                },
                Some(110),
            )
            .unwrap();
        assert!(model.provider_identity() != old_identity);

        for format in [ResponseFormat::Json, ResponseFormat::EventStream] {
            let body = model.encode(&request, format).unwrap();
            let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(body[output_key], 64);
            assert_eq!(body["temperature"], 0.3);
            assert_eq!(body["top_p"], 0.8);
            assert!(body.get("max_tokens").is_none());
            assert!(body.get("stop").is_none());
        }
        let mut controls = CallControls::default();
        controls.temperature = Some(0.5);
        controls.top_p = Some(0.6);
        controls.max_output_tokens_override = Some(104);
        if protocol == HttpsModelProtocol::OpenAiChat {
            controls.stop = Some(vec!["<END>".into(), "<DONE>".into()]);
        }
        for (controls, temperature, top_p, output_tokens) in [
            (CallControls::default(), 0.3, 0.8, 64),
            (controls, 0.5, 0.6, 104),
        ] {
            let body = RequestOverrides::from_call(&controls, None)
                .scope(async { model.encode(&request, ResponseFormat::EventStream) })
                .await
                .unwrap();
            let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(body[output_key], output_tokens);
            assert_eq!(body["temperature"], temperature);
            assert_eq!(body["top_p"], top_p);
            if let Some(stop) = &controls.stop {
                assert_eq!(body["stop"], json!(stop));
            } else {
                assert!(body.get("stop").is_none());
            }
        }

        let capability_error = gateway
            .model("test-model".into())
            .unwrap()
            .with_model_defaults(
                ModelDefaults {
                    max_output_tokens: Some(111),
                    ..ModelDefaults::default()
                },
                Some(110),
            );
        assert!(capability_error.is_err());

        let thinking = model
            .with_model_defaults(
                ModelDefaults {
                    temperature: Some(0.3),
                    enable_thinking: Some(true),
                    reasoning_effort: Some(ReasoningEffort::High),
                    thinking_format: (protocol == HttpsModelProtocol::OpenAiChat)
                        .then_some(ThinkingFormat::DeepSeek),
                    ..ModelDefaults::default()
                },
                None,
            )
            .unwrap();
        let body = thinking
            .encode(&request, ResponseFormat::EventStream)
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert!(body.get("temperature").is_none());
        match protocol {
            HttpsModelProtocol::OpenAiChat => {
                assert_eq!(body["reasoning_effort"], "high");
                assert_eq!(body["thinking"]["type"], "enabled");
            }
            HttpsModelProtocol::OpenAiResponses => assert_eq!(body["reasoning"]["effort"], "high"),
        }
    }
}

#[tokio::test]
async fn prepared_chat_streams_with_or_without_tools_and_supports_json() {
    use axum::{
        Json, Router,
        response::{
            IntoResponse,
            sse::{Event, Sse},
        },
        routing::post,
    };
    use core_contracts::{ModelProviderInfo, ModelRef};
    use model_access_contracts::inference::{
        AdapterCall, AdapterMessage, CallControls, CallMetadata, CallPurpose, ContentBlock,
        LlmRuntimeApi, MessageContent, PrepareCallOptions, Role, ToolSchema, TransportPreference,
    };
    use std::collections::BTreeMap;
    use tokio::net::TcpListener;

    let builtin_tool = tool_execution_contracts::services::text_tool_name(
        core_contracts::TextOperation::Uppercase,
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let fallback_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let fallback_requests = fallback_count.clone();
    let release_terminal = Arc::new(tokio::sync::Notify::new());
    let upstream_gate = release_terminal.clone();
    let router = Router::new().route(
        "/v1/chat/completions",
        post(move |Json(request): Json<Value>| {
            let fallback_requests = fallback_requests.clone();
            let upstream_gate = upstream_gate.clone();
            async move {
                let messages = request["messages"].as_array().unwrap();
                let failure = match messages[0]["content"].as_str() {
                    Some("length without usage") => Some(("length", true)),
                    Some("filter without usage") => Some(("content_filter", true)),
                    Some("clean eof after usage" | "updated usage") => Some(("stop", false)),
                    _ => None,
                };
                if let Some((reason, done)) = failure {
                    assert_eq!(request["stream"], true);
                    let mut frames = vec![Ok::<_, std::convert::Infallible>(
                        Event::default().data(json!({
                            "choices":[{"index":0,"delta":{"content":"partial"},"finish_reason":reason}]
                        }).to_string())
                    )];
                    if done {
                        frames.push(Ok(Event::default().data("[DONE]")));
                    } else {
                        frames.push(Ok(Event::default().data(json!({
                            "choices": [],
                            "usage": {"prompt_tokens":15,"completion_tokens":3,"total_tokens":18}
                        }).to_string())));
                    }
                    if messages[0]["content"] == "updated usage" {
                        frames.push(Ok(Event::default().data(json!({
                            "choices": [],
                            "usage": {"prompt_tokens":16,"completion_tokens":3,"total_tokens":19}
                        }).to_string())));
                        frames.push(Ok(Event::default().data("[DONE]")));
                    }
                    return Sse::new(futures_util::stream::iter(frames)).into_response();
                }
                if messages[0]["content"] == "gateway JSON" {
                    fallback_requests.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    assert_eq!(request["stream"], true);
                    return Json(json!({
                        "choices":[{"message":{"role":"assistant","content":"recovered"},"finish_reason":"stop"}],
                        "usage":{"prompt_tokens":15,"completion_tokens":3,"total_tokens":18}
                    })).into_response();
                }
                if messages[0]["content"] == "plain JSON" {
                    assert_eq!(request["stream"], false);
                    assert!(request.get("tools").is_none());
                    assert_eq!(request["enable_thinking"], false);
                    assert!(request.get("thinking").is_none());
                    assert!(request.get("reasoning_effort").is_none());
                    return Json(json!({
                        "choices":[{"message":{"role":"assistant","content":"done",
                            "reasoning_content":"resolved"},"finish_reason":"stop"}],
                        "usage":{"prompt_tokens":15,"completion_tokens":3,"total_tokens":18}
                    })).into_response();
                }
                assert_eq!(request["stream"], true);
                assert_eq!(request["stop"], json!(["<END>"]));
                assert!(request.get("enable_thinking").is_none());
                let partial_tool = messages.len() == 1 && messages[0]["content"] == "run echo";
                let (message, finish) = match messages.as_slice() {
                    [user] if user["content"] == "tagged stream" => {
                        (json!({"role":"assistant","content":"<think>check</think>answer"}), "stop")
                    }
                    [user] if user["content"] == "plain stream" => {
                        assert!(request.get("tools").is_none());
                        (json!({"role":"assistant","content":"working","reasoning":{"kind":"metadata"},"reasoning_content":"check input"}), "stop")
                    }
                    [user] if user["content"] == "truncated tool" => {
                        (json!({"role":"assistant","content":"partial","tool_calls":[{
                            "index":0,"id":"call-3","type":"function",
                            "function":{"name":builtin_tool,"arguments":"{\"text\":"}
                        }]}), "length")
                    }
                    [user] if user["content"] == "run built-in" => {
                        assert_eq!(request["tools"][0]["function"]["name"], builtin_tool);
                        (json!({"role":"assistant","tool_calls":[{
                            "index":0,"id":"call-2","type":"function",
                            "function":{"name":builtin_tool,"arguments":r#"{"text":"hello"}"#}
                        }]}), "tool_calls")
                    }
                    [user] => {
                        assert_eq!(user["content"], "run echo");
                        assert_eq!(request["tools"][0]["function"]["name"], "echo");
                        (
                            json!({"role":"assistant","content":"working","reasoning_content":"check input","tool_calls":[{"index":0,"id":"call-1","type":"function",
                        "function":{"name":"echo","arguments":"{\"command\":\""}}]}),
                            "tool_calls",
                        )
                    }
                    [user, assistant, result] => {
                        assert_eq!(user["content"], "run echo");
                        assert_eq!(assistant["tool_calls"][0]["id"], "call-1");
                        assert_eq!(assistant["reasoning_content"],"check input");
                        assert_eq!(
                            result,
                            &json!({"role":"tool","tool_call_id":"call-1","content":"hello"})
                        );
                        (json!({"role":"assistant","content":"done"}), "stop")
                    }
                    _ => panic!("unexpected chat message count"),
                };
                Sse::new(async_stream::stream! {
                    yield Ok::<_, std::convert::Infallible>(Event::default().data(
                        json!({"choices":[{"index":0,"delta":message}]}).to_string()
                    ));
                    if partial_tool {
                        yield Ok(Event::default().data(json!({
                            "choices":[{"index":0,"delta":{"content":" now","tool_calls":[
                                {"index":0,"function":{"arguments":"echo hello\"}"}}
                            ]}}]
                        }).to_string()));
                        upstream_gate.notified().await;
                    }
                    yield Ok(Event::default().data(json!({
                        "choices":[{"index":0,"delta":{},"finish_reason":finish}],
                        "usage":{"prompt_tokens":15,"completion_tokens":3,"total_tokens":18}
                    }).to_string()));
                    yield Ok(Event::default().data("[DONE]"));
                }).into_response()
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let gateway = HttpsModelGateway::with_profile_and_http_policy(
        &format!("http://{address}/v1"),
        "fixture",
        HttpsModelProtocol::OpenAiChat.profile(),
        HttpsCodecRegistry::builtins(),
        true,
    )
    .unwrap();
    let model = ModelRef {
        provider_id: Some("fixture".into()),
        model_id: "chat".into(),
    };
    let adapter = gateway
        .model_with_defaults(
            &model.model_id,
            serde_json::from_value(
                json!({"thinkingFormat":"qwen","reasoningTags":true,"replayReasoning":true}),
            )
            .unwrap(),
            None,
        )
        .unwrap();
    let catalog = crate::model_catalog(
        model.clone(),
        vec![ModelProviderInfo {
            id: model.provider_id.clone().unwrap(),
            name: "Fixture".into(),
            models: vec![model.model_id.clone()],
            default_model: model.model_id.clone(),
        }],
        BTreeMap::from([(model.clone(), adapter)]),
    );
    let context = || {
        let mut ctx = CallContext::new(
            "request".into(),
            "trace".into(),
            Instant::now() + Duration::from_secs(10),
            "owner".into(),
        );
        ctx.session_id = Some("replay-session".into());
        ctx
    };
    let runtime = crate::ScopedModelRuntime::for_catalog(
        &catalog,
        None,
        None,
        context(),
        crate::CodecRegistry {
            contains: |profile| profile == "openai-chat",
            register: |_, _| unreachable!(),
        },
    )
    .with_fixed_target(model_access_contracts::inference::ModelTargetOptions {
        route: model.provider_id.clone(),
        model_id: Some(model.model_id.clone()),
    });
    let mut call = AdapterCall {
        messages: vec![AdapterMessage {
            role: Role::User,
            content: MessageContent::Text("run echo".into()),
        }],
        system: vec![],
        tools: vec![ToolSchema {
            name: "echo".into(),
            description: None,
            input_schema: json!({"type":"object","properties":{"command":{"type":"string"}},"required":["command"]}),
            cache_control: None,
            allowed_callers: None,
            defer_loading: None,
            eager_input_streaming: None,
            strict: None,
        }],
        metadata: CallMetadata::default(),
        purpose: CallPurpose::Primary,
        budget: None,
        task_budget: None,
        signal: core_contracts::CancellationToken::new(),
    };
    let mut controls = CallControls::default();
    controls.stop = Some(vec!["<END>".into()]);
    controls.transport = Some(TransportPreference::Stream);
    let options = Some(PrepareCallOptions {
        target: None,
        controls: Some(controls.clone()),
    });
    let prepared = runtime.prepare_call(options.clone(), None).await.unwrap();
    let mut stream = prepared.stream(call.clone());
    assert!(matches!(stream.next().await.unwrap(), Chunk::Start(_)));
    assert!(matches!(
        stream.next().await.unwrap(),
        Chunk::BlockStart {
            block_index: 0,
            r#type: ContentBlockType::Reasoning
        }
    ));
    assert!(matches!(
        stream.next().await.unwrap(),
        Chunk::ReasoningDelta { block_index: 0, .. }
    ));
    assert!(matches!(
        stream.next().await.unwrap(),
        Chunk::BlockStart {
            block_index: 1,
            r#type: ContentBlockType::Text
        }
    ));
    assert!(matches!(
        stream.next().await.unwrap(),
        Chunk::TextDelta { block_index: 1, text } if text == "working"
    ));
    assert!(matches!(
        stream.next().await.unwrap(),
        Chunk::BlockStart {
            block_index: 2,
            r#type: ContentBlockType::ToolUse { id: Some(id), name: Some(name) },
        } if id == "call-1" && name == "echo"
    ));
    assert!(matches!(
        stream.next().await.unwrap(),
        Chunk::ToolCallDelta { block_index: 2, delta } if delta.partial_json == r#"{"command":""#
    ));
    assert!(matches!(
        stream.next().await.unwrap(),
        Chunk::TextDelta { block_index: 1, text } if text == " now"
    ));
    assert!(matches!(
        stream.next().await.unwrap(),
        Chunk::ToolCallDelta { block_index: 2, delta } if delta.partial_json == r#"echo hello"}"#
    ));
    release_terminal.notify_one();
    let mut completed_tool = false;
    let reply = loop {
        match stream.next().await.unwrap() {
            Chunk::BlockCompleted {
                block:
                    ContentBlock::ToolUse {
                        id, name, input, ..
                    },
                ..
            } => {
                assert_eq!(
                    (id.as_str(), name.as_str(), input),
                    ("call-1", "echo", json!({"command":"echo hello"}))
                );
                completed_tool = true;
            }
            Chunk::Finish(reply) => break reply.unwrap(),
            _ => {}
        }
    };
    assert!(completed_tool);
    call.messages.extend([
        AdapterMessage {
            role: Role::Assistant,
            content: MessageContent::Blocks(reply.content),
        },
        AdapterMessage {
            role: Role::User,
            content: MessageContent::Blocks(vec![ContentBlock::ToolResult {
                tool_use_id: "call-1".into(),
                content: Some(MessageContent::Text("hello".into())),
                is_error: Some(false),
                cache_control: None,
            }]),
        },
    ]);
    let reply = runtime
        .prepare_call(options.clone(), None)
        .await
        .unwrap()
        .complete(call.clone())
        .await
        .unwrap();
    assert!(matches!(&reply.content[..], [ContentBlock::Text { text, .. }] if text == "done"));
    call.messages.truncate(1);
    call.messages[0].content = MessageContent::Text("run built-in".into());
    call.tools[0].name = builtin_tool.into();
    call.tools[0].input_schema =
        json!({"type":"object","properties":{"text":{"type":"string"}},"required":["text"]});
    let prepared = runtime.prepare_call(options.clone(), None).await.unwrap();
    let chunks: Vec<_> = prepared.stream(call.clone()).collect().await;
    assert!(matches!(&chunks[..], [
        Chunk::Start(_),
        Chunk::BlockStart { r#type: ContentBlockType::ToolUse { .. }, .. },
        Chunk::ToolCallDelta { delta, .. },
        Chunk::BlockCompleted { block: ContentBlock::ToolUse { name, input, .. }, .. },
        Chunk::Usage(_),
        Chunk::Finish(Ok(_)),
    ] if delta.name.as_deref() == Some(builtin_tool)
        && name == builtin_tool && *input == json!({"text":"hello"})));

    call.messages[0].content = MessageContent::Text("truncated tool".into());
    let prepared = runtime.prepare_call(options.clone(), None).await.unwrap();
    let chunks: Vec<_> = prepared.stream(call.clone()).collect().await;
    assert!(!chunks.iter().any(|chunk| matches!(
        chunk,
        Chunk::BlockCompleted {
            block: ContentBlock::ToolUse { .. },
            ..
        }
    )));
    assert!(
        matches!(&chunks[..], [.., Chunk::Usage(usage), Chunk::Finish(Ok(reply))]
        if reply.finish == model_access_contracts::inference::StopReason::MaxTokens
            && reply.usage == *usage && usage.input_tokens == 15 && usage.output_tokens == 3
            && matches!(reply.content.as_slice(), [ContentBlock::Text { text, .. }] if text == "partial"))
    );

    call.tools.clear();
    call.messages[0].content = MessageContent::Text("plain stream".into());
    let prepared = runtime.prepare_call(options.clone(), None).await.unwrap();
    let chunks: Vec<_> = prepared.stream(call.clone()).collect().await;
    assert!(matches!(&chunks[..], [
        Chunk::Start(_),
        Chunk::BlockStart { block_index: 0, r#type: ContentBlockType::Reasoning },
        Chunk::ReasoningDelta { block_index: 0, .. },
        Chunk::BlockStart { block_index: 1, r#type: ContentBlockType::Text },
        Chunk::TextDelta { block_index: 1, text },
        Chunk::BlockCompleted { .. },
        Chunk::BlockCompleted { .. },
        Chunk::Usage(_),
        Chunk::Finish(Ok(_)),
    ] if text == "working"));

    let provider = catalog.resolve(&model).unwrap();
    let kernel_messages = [KernelMessage::User("plain stream".into())];
    let kernel_request = KernelModelRequest {
        messages: &kernel_messages,
        remaining_tokens: 128,
        remaining_cost_micros: 0,
    };
    let turn_runtime = crate::ScopedModelRuntime::for_turn(
        &provider,
        &kernel_request,
        context(),
        crate::CodecRegistry::https_builtins(),
        None,
    );
    let prepared = turn_runtime
        .prepare_call(options.clone(), None)
        .await
        .unwrap();
    let chunks: Vec<_> = prepared.stream(call.clone()).collect().await;
    assert!(matches!(&chunks[..], [
        Chunk::Start(_),
        Chunk::BlockStart { r#type: ContentBlockType::Text, .. },
        Chunk::TextDelta { text, .. },
        Chunk::BlockCompleted { block: ContentBlock::Text { .. }, .. },
        Chunk::Usage(usage),
        Chunk::Finish(Ok(reply)),
    ] if text == "working" && usage.input_tokens == 15
        && matches!(reply.content.as_slice(), [ContentBlock::Text { text, .. }] if text == "working")));

    for (prompt, expected) in [("clean eof after usage", 15), ("updated usage", 16)] {
        call.messages[0].content = MessageContent::Text(prompt.into());
        let prepared = runtime.prepare_call(options.clone(), None).await.unwrap();
        let reply = prepared.complete(call.clone()).await.unwrap();
        assert_eq!(reply.usage.input_tokens, expected);
        assert!(
            matches!(reply.content.as_slice(), [ContentBlock::Text { text, .. }] if text == "partial")
        );
    }
    for (prompt, category, input_tokens) in [
        (
            "length without usage",
            ErrorCategory::ResourceExhausted,
            None,
        ),
        (
            "filter without usage",
            ErrorCategory::PermissionDenied,
            None,
        ),
    ] {
        call.messages[0].content = MessageContent::Text(prompt.into());
        let prepared = runtime.prepare_call(options.clone(), None).await.unwrap();
        let failure = prepared.complete(call.clone()).await.unwrap_err();
        assert_eq!(failure.category, category, "{prompt}");
        assert_eq!(
            failure.usage.map(|usage| usage.input_tokens),
            input_tokens,
            "{prompt}"
        );
    }

    {
        use cordis_plugin_sdk::{InjectSpec, Listener, ListenerOptions, PluginRunContext, Runtime};
        use core_runtime_services::llm::SessionModelFallback;
        use model_access_contracts::events::StreamingFallbackEvent;
        let bus = Runtime::new(tokio::runtime::Handle::current());
        let (send, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let (tx, mut ctx) = tokio::sync::mpsc::unbounded_channel();
        let _plugin = bus
            .context()
            .inject(
                "test.gateway-json",
                InjectSpec::none(),
                move |plugin: PluginRunContext| {
                    let send = send.clone();
                    plugin
                        .on(Listener::<StreamingFallbackEvent>::sync(move |_, event| {
                            send.send(event.session_id.clone()).unwrap();
                            Ok(())
                        })
                        .options(ListenerOptions::global()))
                        .unwrap();
                    tx.send(plugin).unwrap();
                    async { Ok::<_, std::io::Error>(()) }
                },
            )
            .await
            .unwrap();
        let events =
            crate::model_events::ModelNotifications::new(ctx.recv().await.unwrap()).unwrap();
        let mut session = context();
        session.session_id = Some(core_contracts::SessionId::from("gateway"));
        let selected = crate::ScopedModelRuntime::for_catalog(
            &catalog,
            None,
            None,
            session.clone(),
            crate::CodecRegistry {
                contains: |profile| profile == "openai-chat",
                register: |_, _| unreachable!(),
            },
        )
        .with_events(events);
        let mut selected_options = options.clone().unwrap();
        selected_options.target = Some(model_access_contracts::inference::ModelTargetOptions {
            route: model.provider_id.clone(),
            model_id: Some(model.model_id.clone()),
        });
        call.messages[0].content = MessageContent::Text("gateway JSON".into());
        let prepared = SessionModelFallback::Selected(model.clone())
            .scope(
                &session,
                selected.prepare_call(Some(selected_options), None),
            )
            .await
            .unwrap();
        let reply = prepared.complete(call.clone()).await.unwrap();
        assert!(
            matches!(&reply.content[..], [ContentBlock::Text { text, .. }] if text == "recovered")
        );
        assert_eq!(fallback_count.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(rx.try_recv().unwrap().as_deref(), Some("gateway"));
        assert!(rx.try_recv().is_err());
    }
    call.messages[0].content = MessageContent::Text("tagged stream".into());
    let reply = runtime
        .prepare_call(options.clone(), None)
        .await
        .unwrap()
        .complete(call.clone())
        .await
        .unwrap();
    assert!(matches!(&reply.content[..], [
        ContentBlock::Thinking { thinking, .. },
        ContentBlock::Text { text, .. },
    ] if text == "answer" && thinking == "check"));

    call.messages[0].content = MessageContent::Text("plain JSON".into());
    controls.transport = Some(TransportPreference::NonStream);
    let mut unsupported = controls.clone();
    unsupported.effort_value = Some(model_access_contracts::inference::EffortValue(
        "high".into(),
    ));
    let prepared = runtime
        .prepare_call(
            Some(PrepareCallOptions {
                target: None,
                controls: Some(unsupported),
            }),
            None,
        )
        .await
        .unwrap();
    let failure = prepared.complete(call.clone()).await.unwrap_err();
    assert_eq!(
        failure.error_code.as_deref(),
        Some("unsupported_thinking_control")
    );
    controls.thinking = Some(ThinkingConfig::Disabled);
    let prepared = runtime
        .prepare_call(
            Some(PrepareCallOptions {
                target: None,
                controls: Some(controls),
            }),
            None,
        )
        .await
        .unwrap();
    let reply = prepared.complete(call).await.unwrap();
    assert!(matches!(&reply.content[..], [
        ContentBlock::Text { text, .. },
        ContentBlock::Thinking { thinking, .. },
    ] if text == "done" && thinking == "resolved"));
    server.abort();
}

#[tokio::test]
async fn http_body_cut_and_clean_eof_without_done_have_distinct_diagnostics() {
    use agent_model_inference_support::observation::ObserveWire;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    for (missing_bytes, stage) in [(8, "response_body"), (0, "missing_sse_terminal")] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gateway = HttpsModelGateway::with_profile_and_http_policy(
            &format!("http://{}/v1", listener.local_addr().unwrap()),
            "fixture",
            HttpsModelProtocol::OpenAiChat.profile(),
            HttpsCodecRegistry::builtins(),
            true,
        )
        .unwrap();
        let model = gateway.model("fixture-model".into()).unwrap();
        let (sent, received) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            assert!(socket.read(&mut [0; 4096]).await.unwrap() > 0);
            let body = if missing_bytes == 0 {
                "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hello\"}}]}\n\n"
            } else {
                // A valid finish and usage cannot turn an HTTP body error into a clean EOF.
                "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hello\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":7,\"completion_tokens\":3}}\n\n"
            };
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len() + missing_bytes,
            );
            socket.write_all(response.as_bytes()).await.unwrap();
            let _ = received.await;
            socket.shutdown().await.unwrap();
        });
        let wire = ObserveWire::default();
        let messages = [KernelMessage::User("fixture".into())];
        let request = KernelModelRequest {
            messages: &messages,
            remaining_tokens: 40,
            remaining_cost_micros: 0,
        };
        let context = CallContext::new(
            "request".into(),
            "trace".into(),
            Instant::now() + Duration::from_secs(5),
            "owner".into(),
        );
        wire.scope(async {
            let mut chunks = ModelAdapter::stream(&model, request, context);
            assert!(matches!(chunks.next().await, Some(ModelChunk::Start(_))));
            assert!(matches!(
                chunks.next().await,
                Some(ModelChunk::TextDelta { .. })
            ));
            let _ = sent.send(());
            let Some(ModelChunk::Finish(Err(e))) = chunks.next().await else {
                panic!("missing terminal failure")
            };
            assert_eq!(e.upstream_status(), Some(200));
            assert_eq!(e.public_http_status(), 502);
            assert_eq!(
                e.detail(),
                Some(core_contracts::ModelFailureDetail::Truncated)
            );
            let stage = e.diagnostics().unwrap().stage;
            if missing_bytes == 0 {
                assert_eq!(stage, Some(core_contracts::ModelFailureStage::Decode));
                assert_eq!(e.public_code(), "missing_sse_terminal");
            } else {
                assert_eq!(stage, Some(core_contracts::ModelFailureStage::ResponseBody));
                assert!(matches!(
                    e.public_code(),
                    "unexpected_eof" | "connection_reset" | "response_body_read_failed"
                ));
            }
            assert!(chunks.next().await.is_none());
        })
        .await;
        server.await.unwrap();
        let d = wire.snapshot().diagnostics;
        assert_eq!(d.http_status, Some(200));
        assert_eq!(d.sse_frames, Some(1));
        assert_eq!(d.terminal_received, Some(false));
        assert_eq!(d.failure_stage, Some(stage));
    }
}
