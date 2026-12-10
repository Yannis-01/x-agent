//! 回环模型的流式文本、工具碎片和最终 Token 回执。

use axum::{Json, Router, body::Body, http::Response, routing::post};
use codeagent_plugin_model_providers::LoopbackModelProvider;
use core_contracts::{CallContext, ErrorCategory, TransientUpdate};
use core_contracts::{
    KernelMessage, KernelModelProvider, KernelModelRequest, ModelAction, TextOperation,
};
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::oneshot,
    task::JoinHandle,
};

const USAGE: &str = r#"{"choices":[],"usage":{"prompt_tokens":7,"completion_tokens":3,"total_tokens":10,"prompt_tokens_details":{"cached_tokens":2}}}"#;

fn event(value: Value) -> String {
    format!("data: {value}\r\n\r\n")
}

fn delta(value: Value, reason: Option<&str>) -> String {
    event(json!({ "choices": [{"index": 0, "delta": value, "finish_reason": reason}] }))
}

fn end(reason: &str) -> String {
    format!(
        "{}data: {USAGE}\n\ndata: [DONE]\n\n",
        delta(json!({}), Some(reason))
    )
}

async fn provider(
    body: String,
    content_type: &'static str,
) -> (LoopbackModelProvider, JoinHandle<()>) {
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move |Json(request): Json<Value>| {
            let body = body.clone();
            async move {
                assert_eq!(request["stream"], true);
                assert_eq!(request["stream_options"]["include_usage"], true);
                Response::builder()
                    .header("Content-Type", content_type)
                    .body(Body::from(body))
                    .unwrap()
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let provider = LoopbackModelProvider::new(listener.local_addr().unwrap(), "model", None)
        .unwrap()
        .with_streaming();
    let worker = tokio::spawn(async { axum::serve(listener, app).await.unwrap() });
    (provider, worker)
}

async fn ask(
    provider: &LoopbackModelProvider,
) -> Result<core_contracts::ModelReply, core_contracts::ModelFailure> {
    ask_with_context(provider, call_context()).await
}

fn call_context() -> CallContext {
    CallContext::new(
        "request".into(),
        "trace".into(),
        Instant::now() + Duration::from_secs(5),
        "owner".into(),
    )
}

async fn ask_with_context(
    provider: &LoopbackModelProvider,
    context: CallContext,
) -> Result<core_contracts::ModelReply, core_contracts::ModelFailure> {
    provider
        .complete(
            KernelModelRequest {
                messages: &[KernelMessage::User("hi".into())],
                remaining_tokens: 50,
                remaining_cost_micros: 0,
            },
            context,
        )
        .await
}

#[tokio::test]
async fn assembles_streamed_text_and_measured_usage() {
    let body = format!(
        ": heartbeat\r\n\r\n{}{}{}",
        delta(
            json!({"role":"assistant","content":"你","reasoning_content":"not for the consumer"}),
            None
        ),
        delta(json!({"content":"好"}), None),
        end("stop")
    );
    let (provider, worker) = provider(body, "text/event-stream; charset=utf-8").await;
    let reply = ask(&provider).await.unwrap();
    assert!(matches!(reply.action, ModelAction::Final(text) if text == "你好"));
    assert_eq!(reply.usage.input_tokens, 7);
    assert_eq!(reply.usage.output_tokens, 3);
    assert_eq!(reply.usage.cached_input_tokens, 2);
    worker.abort();
}

#[tokio::test]
async fn tool_fragments_form_one_authorized_strict_function_call() {
    let body = format!(
        "{}{}{}",
        delta(
            json!({"role":"assistant","tool_calls":[{"index":0,"id":"call-","type":"function",
            "function":{"name":"count_","arguments":"{\"text\":\""}}]}),
            None
        ),
        delta(
            json!({"tool_calls":[{"index":0,"id":"42","function":{"name":"characters","arguments":"你好\"}"}}]}),
            None
        ),
        end("tool_calls")
    );
    let (provider, worker) = provider(body, "text/event-stream").await;
    let disabled = ask(&provider).await.unwrap_err();
    assert_eq!(disabled.category, ErrorCategory::Validation);
    let mut context = call_context();
    context.set_transient_sink(|_| panic!("tool arguments are not streamed as text"));
    let reply = ask_with_context(
        &provider.with_text_tools(vec![TextOperation::CountCharacters]),
        context,
    )
    .await
    .unwrap();
    assert!(
        matches!(reply.action, ModelAction::TextTool(call) if call.call_id == "call-42"
        && call.operation == TextOperation::CountCharacters && call.text == "你好")
    );
    worker.abort();
}

#[tokio::test]
async fn emits_visible_text_before_a_large_stream_finishes() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let provider = LoopbackModelProvider::new(listener.local_addr().unwrap(), "model", None)
        .unwrap()
        .with_streaming();
    let (seen, wait_until_seen) = oneshot::channel();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        assert!(stream.read(&mut [0_u8; 1024]).await.unwrap() > 0);
        let prefix = delta(
            json!({
                "role": "assistant",
                "reasoning_content": "private",
                "content": "汉"
            }),
            None,
        );
        let suffix = end("stop");
        let heartbeats = ": heartbeat\r\n\r\n".repeat(80_000);
        let headers = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n",
            heartbeats.len() + prefix.len() + suffix.len(),
        );
        stream.write_all(headers.as_bytes()).await.unwrap();
        stream.write_all(heartbeats.as_bytes()).await.unwrap();
        stream.write_all(prefix.as_bytes()).await.unwrap();
        // 只有应用收到正文增量后才让对端给出终止和用量回执。
        wait_until_seen.await.unwrap();
        stream.write_all(suffix.as_bytes()).await.unwrap();
    });
    let observed = Arc::new(Mutex::new((Some(seen), Vec::new())));
    let mut context = call_context();
    let sink = observed.clone();
    context.set_transient_sink(move |update| {
        if let TransientUpdate::Token(text) = update {
            let mut state = sink.lock().unwrap();
            state.1.push(text.to_owned());
            if let Some(seen) = state.0.take() {
                seen.send(()).unwrap();
            }
        }
    });
    let reply = ask_with_context(&provider, context).await.unwrap();
    assert!(matches!(reply.action, ModelAction::Final(text) if text == "汉"));
    assert_eq!(observed.lock().unwrap().1, ["汉"]);
    server.await.unwrap();
}

#[tokio::test]
async fn cancellation_after_a_delta_closes_the_socket_without_final_usage() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let provider = LoopbackModelProvider::new(listener.local_addr().unwrap(), "model", None)
        .unwrap()
        .with_streaming();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut request = [0_u8; 1024];
        assert!(stream.read(&mut request).await.unwrap() > 0);
        let event = delta(json!({ "content": "first" }), None);
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n{event}",
            event.len() + 1_024,
        );
        stream.write_all(response.as_bytes()).await.unwrap();
        while stream.read(&mut request).await.unwrap_or(0) > 0 {}
    });
    let mut context = call_context();
    let cancel = context.cancellation_token.clone();
    context.set_transient_sink(move |update| {
        if let TransientUpdate::Token("first") = update {
            cancel.cancel();
        }
    });
    let failure = ask_with_context(&provider, context).await.unwrap_err();
    assert_eq!(failure.category, ErrorCategory::Cancelled);
    assert!(failure.usage.is_none());
    tokio::time::timeout(Duration::from_secs(1), server)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn rejects_non_sse_media_and_oversized_sse_field() {
    for (body, media, expected) in [
        (end("stop"), "application/json", ErrorCategory::Validation),
        (
            format!("data: {}\n\n", "x".repeat(512 * 1024)),
            "text/event-stream",
            ErrorCategory::ResourceExhausted,
        ),
    ] {
        let (provider, worker) = provider(body, media).await;
        assert_eq!(ask(&provider).await.unwrap_err().category, expected);
        worker.abort();
    }
}

#[test]
fn enabling_streaming_pins_a_distinct_configuration() {
    let provider =
        LoopbackModelProvider::new("127.0.0.1:1234".parse().unwrap(), "model", None).unwrap();
    let original = provider.approval_provider_identity().unwrap().config_digest;
    let streaming = provider.with_streaming();
    assert!(streaming.pins_dispatch_configuration());
    assert_ne!(
        streaming
            .approval_provider_identity()
            .unwrap()
            .config_digest,
        original
    );
}

#[tokio::test]
async fn interrupted_and_unmeasured_streams_do_not_produce_success_or_settlement() {
    let prefix = delta(json!({"content":"partial"}), None);
    for (suffix, expected) in [
        (delta(json!({}), Some("stop")), ErrorCategory::Unavailable),
        (
            format!("{}data: [DONE]\n\n", delta(json!({}), Some("stop"))),
            ErrorCategory::Validation,
        ),
        (
            format!("data: {USAGE}\n\ndata: [DONE]\n\n"),
            ErrorCategory::Validation,
        ),
        (
            "event: error\ndata: {}\n\n".to_owned(),
            ErrorCategory::Validation,
        ),
        (
            format!(
                "{}{}data: [DONE]\n\n",
                end("stop").replace("data: [DONE]\n\n", ""),
                delta(json!({"content":"extra"}), None)
            ),
            ErrorCategory::Validation,
        ),
    ] {
        let (provider, worker) = provider(format!("{prefix}{suffix}"), "text/event-stream").await;
        let error = ask(&provider).await.unwrap_err();
        assert_eq!(error.category, expected);
        assert!(error.usage.is_none());
        worker.abort();
    }
}

#[tokio::test]
async fn validated_terminal_rejection_preserves_only_real_usage() {
    for (reason, expected) in [
        ("length", ErrorCategory::ResourceExhausted),
        ("content_filter", ErrorCategory::PermissionDenied),
    ] {
        let (provider, worker) = provider(
            format!(
                "{}{}",
                delta(json!({"content":"partial"}), None),
                end(reason)
            ),
            "text/event-stream",
        )
        .await;
        let error = ask(&provider).await.unwrap_err();
        assert_eq!(error.category, expected);
        assert_eq!(error.usage.unwrap().output_tokens, 3);
        worker.abort();
    }
    let invalid = end("length").replace("\"total_tokens\":10", "\"total_tokens\":9");
    let (provider, worker) = provider(invalid, "text/event-stream").await;
    let error = ask(&provider).await.unwrap_err();
    assert_eq!(error.category, ErrorCategory::ResourceExhausted);
    assert!(error.usage.is_none());
    worker.abort();
}

#[tokio::test]
async fn a_chunk_already_marked_as_filtered_does_not_emit_its_content() {
    let filtered = delta(
        json!({"role":"assistant","content":"filtered fixture"}),
        Some("content_filter"),
    );
    let body = format!("{filtered}data: {USAGE}\n\ndata: [DONE]\n\n");
    let (provider, worker) = provider(body, "text/event-stream").await;
    let mut context = call_context();
    context.set_transient_sink(|_| panic!("a known rejection must not emit additional text"));
    let error = ask_with_context(&provider, context).await.unwrap_err();
    assert_eq!(error.category, ErrorCategory::PermissionDenied);
    assert_eq!(error.usage.unwrap().input_tokens, 7);
    worker.abort();
}
