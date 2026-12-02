use super::*;
use core_contracts::KernelMessage;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

const ENDPOINT: &str = "https://models.example.test/api/paas/v4/chat/completions";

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

#[test]
fn model_directory_preserves_id_spelling_and_ignores_duplicates() {
    assert_eq!(
        decode_model_list(br#"{"object":"list","data":[{"id":"test/GLM","object":"model"},{"id":"test/glm"},{"id":"test/GLM"}]}"#)
            .unwrap(),
        ["test/GLM", "test/glm"],
    );
    for body in [
        br#"{"data":[{"id":" "}]}"#.as_slice(),
        br#"{"data":[{"id":"test/a\nb"}]}"#,
        br#"{"data":[{}]}"#,
        br#"{"error":{"message":"unavailable"}}"#,
    ] {
        assert_eq!(
            decode_model_list(body).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }
}

#[tokio::test]
async fn each_https_route_encodes_its_endpoint_model_and_credential() {
    let messages = [KernelMessage::User("hello".into())];
    let request = KernelModelRequest {
        messages: &messages,
        remaining_tokens: 40,
        remaining_cost_micros: 0,
    };
    for (endpoint, model, token, disable_thinking) in [
        (
            "https://other.example.test/chat/completions",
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
        provider.complete(request, context).await.unwrap_err(),
        ErrorCategory::Timeout
    );
}
