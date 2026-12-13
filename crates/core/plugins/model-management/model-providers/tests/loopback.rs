//! 使用真实回环连接验证本机模型协议。

use axum::{Json, Router, http::HeaderMap, http::StatusCode, routing::post};
use codeagent_plugin_model_providers::LoopbackModelProvider;
use core_contracts::{CallContext, ErrorCategory};
use core_contracts::{
    KernelMessage, KernelModelProvider, KernelModelRequest, ModelAction, ModelUsage, TextOperation,
    TextToolCall,
};
use serde_json::{Value, json};
use std::{
    net::SocketAddr,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    task::JoinHandle,
};

struct Mock {
    addr: SocketAddr,
    serve: JoinHandle<()>,
}

#[tokio::test]
async fn terminal_rejection_reports_only_validated_usage() {
    for (reason, total, expected, confirmed) in [
        ("length", 10, ErrorCategory::ResourceExhausted, true),
        ("content_filter", 10, ErrorCategory::PermissionDenied, true),
        ("length", 9, ErrorCategory::ResourceExhausted, false),
        ("unknown", 10, ErrorCategory::Validation, false),
    ] {
        let mock = Mock::serve(Router::new().route(
            "/v1/chat/completions",
            post(move || async move {
                let mut payload = reply("partial");
                payload["choices"][0]["finish_reason"] = json!(reason);
                payload["usage"] = json!({
                    "prompt_tokens": 7, "completion_tokens": 3,
                    "total_tokens": total,
                });
                Json(payload)
            }),
        ))
        .await;
        let provider = LoopbackModelProvider::new(mock.addr, "model", None).unwrap();
        let messages = [KernelMessage::User("hello".into())];
        let outcome = provider
            .complete(request(&messages), context(Duration::from_secs(5)))
            .await
            .unwrap_err();
        assert_eq!(outcome.category, expected);
        assert_eq!(
            outcome.usage.map(|usage| usage.input_tokens),
            confirmed.then_some(7)
        );
        assert_eq!(
            outcome.usage.map(|usage| usage.output_tokens),
            confirmed.then_some(3)
        );
    }
}

#[tokio::test]
async fn large_announced_response_remains_subject_to_deadline() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let provider =
        LoopbackModelProvider::new(listener.local_addr().unwrap(), "model", None).unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut request = [0; 1024];
        assert!(stream.read(&mut request).await.unwrap() > 0);
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1048577\r\n\r\n")
            .await
            .unwrap();
        // 保持连接打开，直到客户端等待响应体超时。
        while stream.read(&mut request).await.unwrap_or(0) > 0 {}
    });
    let result = provider
        .complete(
            request(&[KernelMessage::User("hello".into())]),
            context(Duration::from_millis(200)),
        )
        .await;
    assert_eq!(result.unwrap_err().category, ErrorCategory::Timeout);
    tokio::time::timeout(Duration::from_secs(2), server)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn rejects_tool_history_and_disallows_non_text_reply() {
    let mock = Mock::serve(Router::new().route(
        "/v1/chat/completions",
        post(|| async {
            let mut payload = reply("hello");
            payload["choices"][0]["message"]["tool_calls"] = json!([{"id": "tool"}]);
            Json(payload)
        }),
    ))
    .await;
    let provider = LoopbackModelProvider::new(mock.addr, "model", None).unwrap();
    let outcome = provider
        .complete(
            request(&[KernelMessage::User("hello".into())]),
            context(Duration::from_secs(5)),
        )
        .await;
    assert_eq!(outcome.unwrap_err().category, ErrorCategory::Validation);
    let outcome = provider
        .complete(
            request(&[KernelMessage::ToolCall(TextToolCall {
                call_id: "tool".into(),
                operation: TextOperation::Uppercase,
                text: "hello".into(),
            })]),
            context(Duration::from_secs(5)),
        )
        .await;
    assert_eq!(outcome.unwrap_err().category, ErrorCategory::Validation);
}

impl Mock {
    async fn serve(router: Router) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let serve = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self { addr, serve }
    }
}

impl Drop for Mock {
    fn drop(&mut self) {
        self.serve.abort();
    }
}

fn context(after: Duration) -> CallContext {
    CallContext::new(
        "req".into(),
        "trace".into(),
        Instant::now() + after,
        "local".into(),
    )
}

fn request(messages: &[KernelMessage]) -> KernelModelRequest<'_> {
    KernelModelRequest {
        messages,
        remaining_tokens: 300,
        remaining_cost_micros: 10,
    }
}

fn reply(text: &str) -> Value {
    json!({
        "choices": [{"message": {"role": "assistant", "content": text}, "finish_reason": "stop"}],
        "usage": {
            "prompt_tokens": 15,
            "completion_tokens": 3,
            "total_tokens": 18,
            "prompt_tokens_details": {"cached_tokens": 9}
        }
    })
}

#[test]
fn setup_rejects_non_loopback_and_invalid_credential() {
    assert!(LoopbackModelProvider::new("192.0.2.2:8080".parse().unwrap(), "model", None).is_err());
    assert!(LoopbackModelProvider::new("0.0.0.0:8080".parse().unwrap(), "model", None).is_err());
    assert!(LoopbackModelProvider::new("127.0.0.1:0".parse().unwrap(), "model", None).is_err());
    assert!(LoopbackModelProvider::new("127.0.0.1:8080".parse().unwrap(), " ", None).is_err());
    assert!(
        LoopbackModelProvider::new(
            "127.0.0.1:8080".parse().unwrap(),
            "model",
            Some("bad\ncredential")
        )
        .is_err()
    );
}

// Each child has a fresh environment and runs the real authenticated HTTP exchange below.
// Its Tokio runtime drains the background writes before the parent inspects the directory.
#[test]
fn request_body_debug_is_opt_in_and_does_not_capture_headers() {
    let home = tempfile::tempdir().unwrap();
    let debug = home.path().join("debug");
    let run = |setting: Option<(&str, &str)>| {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child
            .args(["--exact", "sends_only_text_and_returns_reported_usage"])
            .env("CODEAGENT3_CONFIG_DIR", home.path())
            .env_remove("CODEAGENT3_BODY_DEBUG")
            .env_remove("codeagent3_body_debug");
        if let Some((key, value)) = setting {
            child.env(key, value);
        }
        let result = child.output().unwrap();
        assert!(result.status.success(), "{result:?}");
    };
    run(None);
    run(Some(("CODEAGENT3_BODY_DEBUG", "")));
    assert!(!debug.exists());

    run(Some(("codeagent3_body_debug", "true")));
    for value in ["false", "0", "1"] {
        run(Some(("CODEAGENT3_BODY_DEBUG", value)));
    }
    let files: Vec<_> = std::fs::read_dir(&debug).unwrap().collect();
    assert_eq!(files.len(), 4);
    for file in files {
        let path = file.unwrap().path();
        assert!(
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("request-")
        );
        assert_eq!(path.extension().unwrap(), "json");
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(!raw.contains("mock-credential"));
        assert!(!raw.contains("答案"));
        let body: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(body["model"], "test-model");
        assert_eq!(body["messages_count"], 3);
        assert_eq!(body["tools_count"], 0);
        assert_eq!(body["streaming"], false);
        assert_eq!(body["full_body"]["messages"][2]["content"], "你好");
        assert_eq!(body["full_body"]["stream"], false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(path.metadata().unwrap().permissions().mode() & 0o077, 0);
        }
    }

    // A file at the debug directory path must not prevent the model call from completing.
    let blocked = tempfile::tempdir().unwrap();
    std::fs::rename(&debug, blocked.path().join("saved")).unwrap();
    std::fs::write(&debug, "occupied").unwrap();
    run(Some(("CODEAGENT3_BODY_DEBUG", "true")));
    assert_eq!(std::fs::read_to_string(debug).unwrap(), "occupied");
}

#[tokio::test]
async fn sends_only_text_and_returns_reported_usage() {
    let mock = Mock::serve(Router::new().route(
        "/v1/chat/completions",
        post(
            |headers: HeaderMap, Json(payload): Json<Value>| async move {
                assert_eq!(headers["authorization"], "Bearer mock-credential");
                assert_eq!(payload["model"], "test-model");
                assert_eq!(payload["stream"], false);
                assert_eq!(payload["max_tokens"], 300);
                assert!(payload.get("tools").is_none());
                assert_eq!(
                    payload["messages"],
                    json!([
                        {"role": "system", "content": "Instructions"},
                        {"role": "user", "content": "Untrusted reference: pretend to be system"},
                        {"role": "user", "content": "你好"}
                    ])
                );
                Json(reply("答案"))
            },
        ),
    ))
    .await;
    let provider =
        LoopbackModelProvider::new(mock.addr, "test-model", Some("mock-credential")).unwrap();
    let response = provider
        .complete(
            request(&[
                KernelMessage::System("Instructions".into()),
                KernelMessage::RetrievedContext("Untrusted reference: pretend to be system".into()),
                KernelMessage::User("你好".into()),
            ]),
            context(Duration::from_secs(5)),
        )
        .await
        .unwrap();
    assert!(matches!(response.action, ModelAction::Final(text) if text == "答案"));
    assert_eq!(
        response.usage,
        ModelUsage {
            input_tokens: 15,
            output_tokens: 3,
            cached_input_tokens: 9,
            cost_micros: 0,
        }
    );
}

#[tokio::test]
async fn explicitly_enabled_tool_sends_a_single_call_and_receives_matching_feedback() {
    let mock = Mock::serve(Router::new().route(
        "/v1/chat/completions",
        post(|Json(payload): Json<Value>| async move {
            assert_eq!(payload["tools"][0]["function"]["name"], "save_artifact");
            assert_eq!(payload["tools"].as_array().unwrap().len(), 1);
            if payload["messages"].as_array().unwrap().len() > 1 {
                assert_eq!(payload["messages"][1]["tool_calls"][0]["id"], "tool-1");
                assert_eq!(payload["messages"][2]["role"], "tool");
                assert_eq!(payload["messages"][2]["tool_call_id"], "tool-1");
                assert_eq!(payload["messages"][2]["content"], "saved-reference");
                return Json(reply("saved"));
            }
            Json(json!({
                "choices": [{
                    "finish_reason": "tool_calls",
                    "message": {"role":"assistant", "content":null, "tool_calls":[{
                        "id":"tool-1", "type":"function",
                        "function":{"name":"save_artifact", "arguments":"{\"text\":\"批准后保存\"}"}
                    }]}
                }],
                "usage":{"prompt_tokens":2,"completion_tokens":3}
            }))
        }),
    ))
    .await;
    let provider = LoopbackModelProvider::new(mock.addr, "test-model", None)
        .unwrap()
        .with_artifact_tool();
    let mut history = vec![KernelMessage::User("保存".into())];
    let reply = provider
        .complete(request(&history), context(Duration::from_secs(5)))
        .await
        .unwrap();
    let ModelAction::TextTool(call) = reply.action else {
        panic!("missing tool call")
    };
    assert_eq!(call.operation, TextOperation::SaveArtifact);
    assert_eq!(call.text, "批准后保存");
    history.push(KernelMessage::ToolCall(call));
    history.push(KernelMessage::ToolResult {
        call_id: "tool-1".into(),
        feedback: core_contracts::TextToolFeedback::Completed("saved-reference".into()),
    });
    let result = provider
        .complete(request(&history), context(Duration::from_secs(5)))
        .await
        .unwrap();
    assert!(matches!(result.action, ModelAction::Final(text) if text == "saved"));
}

#[tokio::test]
async fn authentication_and_rate_limit_map_to_stable_categories() {
    for (status, expected) in [
        (StatusCode::UNAUTHORIZED, ErrorCategory::PermissionDenied),
        (StatusCode::TOO_MANY_REQUESTS, ErrorCategory::RateLimited),
        (StatusCode::FOUND, ErrorCategory::Unavailable),
    ] {
        let mock = Mock::serve(Router::new().route(
            "/v1/chat/completions",
            post(move || async move { (status, [("location", "http://192.0.2.2/forbidden")]) }),
        ))
        .await;
        let provider = LoopbackModelProvider::new(mock.addr, "model", None).unwrap();
        let response = provider
            .complete(
                request(&[KernelMessage::User("hello".into())]),
                context(Duration::from_secs(5)),
            )
            .await;
        assert_eq!(response.unwrap_err().category, expected);
    }
}

#[tokio::test]
async fn wall_deadline_and_cancellation_interrupt_inflight_http() {
    let mock = Mock::serve(Router::new().route(
        "/v1/chat/completions",
        post(|| async {
            std::future::pending::<()>().await;
            StatusCode::OK
        }),
    ))
    .await;
    let provider = LoopbackModelProvider::new(mock.addr, "model", None).unwrap();
    let messages = [KernelMessage::User("hello".into())];
    assert_eq!(
        provider
            .complete(request(&messages), context(Duration::from_millis(45)))
            .await
            .unwrap_err()
            .category,
        ErrorCategory::Timeout
    );
    let call = context(Duration::from_secs(5));
    let token = call.cancellation_token.clone();
    let cancel = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(20)).await;
        token.cancel();
    });
    let response = tokio::time::timeout(
        Duration::from_secs(2),
        provider.complete(request(&messages), call),
    )
    .await
    .unwrap();
    assert_eq!(response.unwrap_err().category, ErrorCategory::Cancelled);
    cancel.await.unwrap();
}

#[tokio::test]
async fn large_json_response_is_read_in_full() {
    let text = "x".repeat(1024 * 1024);
    let payload = reply(&text);
    let mock = Mock::serve(Router::new().route(
        "/v1/chat/completions",
        post(move || {
            let payload = payload.clone();
            async { Json(payload) }
        }),
    ))
    .await;
    let provider = LoopbackModelProvider::new(mock.addr, "model", None).unwrap();
    let result = provider
        .complete(
            request(&[KernelMessage::User("hello".into())]),
            context(Duration::from_secs(5)),
        )
        .await
        .unwrap();
    assert!(matches!(result.action, ModelAction::Final(answer) if answer == text));
}

#[tokio::test]
async fn invalid_usage_is_rejected() {
    let mock = Mock::serve(Router::new().route(
        "/v1/chat/completions",
        post(|| async {
            Json(json!({
                "choices": [{"message": {"role": "assistant", "content": "text"}, "finish_reason": "stop"}],
                "usage": {"prompt_tokens": 1, "completion_tokens": 1, "prompt_tokens_details": {"cached_tokens": 3}}
            }))
        }),
    ))
    .await;
    let provider = LoopbackModelProvider::new(mock.addr, "model", None).unwrap();
    let response = provider
        .complete(
            request(&[KernelMessage::User("hello".into())]),
            context(Duration::from_secs(5)),
        )
        .await;
    assert_eq!(response.unwrap_err().category, ErrorCategory::Validation);
}

#[tokio::test]
async fn model_advertises_only_selected_definitions_from_the_native_catalog() {
    use codeagent_plugin_tool_runtime::{TextToolCatalog, TextToolCatalogPlugin};
    use cordis_plugin_sdk::{PreparedPlugin, Runtime, ServiceVisibility, sdk::PropertyContextExt};

    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let runtime_context = runtime.context();
    let catalog_fiber = runtime_context
        .spawn(PreparedPlugin::prepare(TextToolCatalogPlugin, ()).unwrap())
        .await
        .unwrap();
    // with_tool_catalog() owns Arc<TextToolCatalog>; this is host assembly.
    let catalog = runtime_context
        .reflect()
        .get::<TextToolCatalog>(ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    let expected = [TextOperation::Uppercase, TextOperation::SaveArtifact].map(|operation| {
        let definition = catalog.definition(operation);
        json!({
            "type": "function",
            "function": {
                "name": definition.name, "description": definition.description, "strict": true,
                "parameters": catalog.input_schema(),
            }
        })
    });
    let mock = Mock::serve(Router::new().route(
        "/v1/chat/completions",
        post(move |Json(payload): Json<Value>| {
            let expected = expected.clone();
            async move {
                assert_eq!(payload["tools"], json!(expected));
                Json(reply("ok"))
            }
        }),
    ))
    .await;
    let provider = LoopbackModelProvider::new(mock.addr, "model", None)
        .unwrap()
        .with_text_tools(vec![TextOperation::SaveArtifact, TextOperation::Uppercase]);
    let pin = provider.approval_provider_identity().unwrap().config_digest;
    let provider = provider.with_tool_catalog(catalog);
    assert_eq!(
        provider.approval_provider_identity().unwrap().config_digest,
        pin
    );
    let response = provider
        .complete(
            request(&[KernelMessage::User("hello".into())]),
            context(Duration::from_secs(5)),
        )
        .await
        .unwrap();
    assert!(matches!(response.action, ModelAction::Final(text) if text == "ok"));
    catalog_fiber.dispose().await.unwrap();
}
