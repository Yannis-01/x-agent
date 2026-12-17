use super::*;
use codeagent_plugin_model_access::ModelProviderPlugin;

#[test]
fn pins_exact_memory_package_and_preserves_legacy_tool_identity() {
    let tool = Some([0x11; 32]);
    let memory = Some([0x33; 32]);
    assert_eq!(combined_fingerprint(None, None), None);
    assert_eq!(combined_fingerprint(tool, None), tool);
    assert_ne!(combined_fingerprint(None, memory), memory);
    let mixed = combined_fingerprint(tool, memory);
    assert_ne!(mixed, combined_fingerprint(tool, Some([0x55; 32])));
    assert_ne!(mixed, combined_fingerprint(None, memory));
    assert_ne!(mixed, combined_fingerprint(memory, tool));
}

#[tokio::test]
async fn loopback_service_returns_mounted_provider_with_pinned_tool_identity() {
    use crate::mock_runtime::agent_loop::KernelModelProvider;

    let mut runtime = super::super::BuiltinRuntime::new();
    let provider = LoopbackModelProvider::new("127.0.0.1:9000".parse().unwrap(), "fixture", None)
        .unwrap()
        .with_tool_fingerprint([0x17; 32]);
    let expected = provider.text_provider_identity().unwrap().config_digest;

    let bound = runtime
        .mount_service::<_, LoopbackModelService>(LoopbackModelPlugin, provider)
        .await
        .unwrap();

    let service = runtime.service::<LoopbackModelService>().unwrap();
    assert_eq!(
        bound.text_provider_identity().unwrap().config_digest,
        expected
    );
    assert!(Arc::ptr_eq(&bound, &service));
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn bound_loopback_turn_streams_text_and_preserves_configured_tool_calls() {
    use crate::mock_runtime::agent_loop::TurnModelRuntime;
    use crate::model_inference::{BoundTurnRuntime, bound_loopback_provider};
    use axum::{
        Json, Router,
        extract::State,
        response::sse::{Event, Sse},
        routing::post,
    };
    use core_contracts::{CallContext, KernelModelRequest};
    use futures_util::StreamExt;
    use model_access_contracts::inference::{
        AdapterCall, AdapterMessage, CallPurpose, Chunk, ContentBlock, MessageContent, Role,
    };
    use serde_json::{Value, json};
    use std::{
        convert::Infallible,
        time::{Duration, Instant},
    };
    use tokio::sync::Notify;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let finish_text = Arc::new(Notify::new());
    let app = Router::new()
        .route(
            "/v1/chat/completions",
            post(|State(finish_text): State<Arc<Notify>>, Json(request): Json<Value>| async move {
                assert_eq!(request["stream"], true);
                assert_eq!(request["tools"][0]["function"]["name"], "save_artifact");
                let is_text = request["messages"][0]["content"] == "text";
                let (delta, reason) = if is_text {
                    (json!({"content": "preview"}), "stop")
                } else {
                    (json!({"tool_calls": [{"index": 0, "id": "save-1", "type": "function", "function": {
                        "name": "save_artifact", "arguments": r#"{"text":"a note"}"#
                    }}]}), "tool_calls")
                };
                let first = json!({"choices": [{"index": 0, "delta": delta}]}).to_string();
                let last = json!({
                    "choices": [{"index": 0, "delta": {}, "finish_reason": reason}],
                    "usage": {"prompt_tokens": 4, "completion_tokens": 2, "total_tokens": 6}
                }).to_string();
                Sse::new(async_stream::stream! {
                    yield Ok::<_, Infallible>(Event::default().data(first));
                    if is_text {
                        // Keep the upstream response open until the consumer sees the text delta.
                        finish_text.notified().await;
                    }
                    yield Ok(Event::default().data(last));
                    yield Ok(Event::default().data("[DONE]"));
                })
            }),
        )
        .with_state(finish_text.clone());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let mut runtime = super::super::BuiltinRuntime::new();
    let service = runtime
        .mount_service::<_, LoopbackModelService>(
            LoopbackModelPlugin,
            LoopbackModelProvider::new(address, "fixture", None)
                .unwrap()
                .with_streaming()
                .with_artifact_tool(),
        )
        .await
        .unwrap();
    let route = bound_loopback_provider(&service);
    let binding = BoundTurnRuntime::new(&route, &crate::ServerState::default());

    for prompt in ["text", "artifact"] {
        let request = KernelModelRequest {
            messages: &[],
            remaining_tokens: 64,
            remaining_cost_micros: 0,
        };
        let context = CallContext::new(
            "request".into(),
            "trace".into(),
            Instant::now() + Duration::from_secs(5),
            "owner".into(),
        );
        let model = binding.bind(&request, context.clone());
        let prepared = model.prepare_call(None, None).await.unwrap();
        let mut stream = prepared.stream(AdapterCall {
            messages: vec![AdapterMessage {
                role: Role::User,
                content: MessageContent::Text(prompt.into()),
            }],
            system: vec![],
            tools: vec![],
            metadata: Default::default(),
            purpose: CallPurpose::Primary,
            budget: None,
            task_budget: None,
            signal: context.cancellation_token.clone(),
        });
        if prompt == "text" {
            tokio::time::timeout(Duration::from_secs(2), async {
                loop {
                    match stream.next().await {
                        Some(Chunk::TextDelta { text, .. }) => {
                            assert_eq!(text, "preview");
                            break;
                        }
                        Some(Chunk::Finish(result)) => {
                            panic!("finished before text delta: {result:?}")
                        }
                        Some(_) => {}
                        None => panic!("stream ended before text delta"),
                    }
                }
            })
            .await
            .expect("text delta should arrive before the upstream response finishes");
            finish_text.notify_one();
        }
        let chunks: Vec<_> = stream.collect().await;
        let Some(Chunk::Finish(Ok(reply))) = chunks.last() else {
            panic!("model turn failed: {chunks:?}")
        };
        assert_eq!(reply.usage.output_tokens, 2);
        if prompt == "artifact" {
            assert!(
                matches!(reply.content.as_slice(), [ContentBlock::ToolUse { id, name, input, .. }]
                if id == "save-1" && name == "save_artifact" && *input == json!({"text": "a note"}))
            );
        }
    }
    server.abort();
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn static_model_admission_does_not_pin_a_retired_provider() {
    use super::super::{BuiltinRuntime, serving::bind_static_provider_admission};
    use crate::ServerState;
    use codeagent_plugin_model_providers::ModelProviderService;
    use cordis_rs::Service;

    let mut runtime = BuiltinRuntime::new();
    let provider = LoopbackModelProvider::new("127.0.0.1:9000".parse().unwrap(), "fixture", None)
        .unwrap()
        .with_tool_fingerprint([0x17; 32]);
    let loopback = runtime
        .mount_service::<_, LoopbackModelService>(LoopbackModelPlugin, provider.clone())
        .await
        .unwrap();
    let generic = runtime
        .mount_service::<_, ModelProviderService>(ModelProviderPlugin::new(), provider)
        .await
        .unwrap();
    let mut state = ServerState::with_auth_token("local");
    bind_static_provider_admission(
        &mut state,
        loopback.as_ref(),
        LoopbackModelService::is_active,
    );
    let select_loopback = state.admission_provider.take().unwrap();
    bind_static_provider_admission(
        &mut state,
        generic.as_ref(),
        ModelProviderService::is_active,
    );
    let select_generic = state.admission_provider.take().unwrap();
    assert!(select_loopback().is_some());
    assert!(select_generic().is_some());
    runtime
        .unmount(&LoopbackModelService::NAME.into())
        .await
        .unwrap();
    runtime
        .unmount(&ModelProviderService::NAME.into())
        .await
        .unwrap();
    assert!(select_loopback().is_none());
    assert!(select_generic().is_none());
}
