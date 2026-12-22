//! 模型请求 waterfall 的端到端验证：真实本地 HTTP 上游 + 真实 Cordis 事件链。

use super::*;
use axum::{
    Router,
    body::Bytes,
    response::{
        IntoResponse,
        sse::{Event, Sse},
    },
    routing::post,
};
use cac_llm_contracts::{
    ModelBlockArgs, ModelBlockEvent, ModelChunkArgs, ModelChunkEvent, ModelChunkView,
    ModelHookError, ModelRequestBeforeArgs, ModelRequestBeforeEvent, ModelRequestBeforeOutput,
    ModelRequestFailedEvent, ModelRequestFailedOutput, ModelRequestFinishedEvent,
    ModelRequestRetriedEvent, ModelRequestStartedEvent, ModelUsageArgs, ModelUsageEvent,
};
use cordis_plugin_sdk::{Context, FiberHandle, InjectSpec, Listener, PluginRunContext, Runtime};
use core_contracts::{
    CallContext, CancellationToken, ErrorCategory, KernelMessage, KernelModelRequest, ModelAction,
    ModelAdapter, ModelChunk,
};
use futures_util::stream;
use model_access_contracts::inference::{
    AdapterCall, AdapterMessage, CallMetadata, CallPurpose, Chunk, ContentBlock, MessageContent,
    Role,
};
use serde_json::json;
use std::{
    convert::Infallible,
    io,
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::net::TcpListener;

fn context() -> CallContext {
    CallContext::new(
        "request".into(),
        "trace".into(),
        Instant::now() + Duration::from_secs(10),
        "owner".into(),
    )
}

/// 在独立插件纤维里注册监听，返回同一作用域的 hook 入口。
///
/// 返回的 [`FiberHandle`] 必须活到断言结束；监听随纤维退役一起撤销。
pub(super) async fn mount_hooks(
    root: &Context,
    register: impl FnOnce(&PluginRunContext) -> Result<(), io::Error> + Send + 'static,
) -> (Arc<crate::hooks::ModelHookBus>, FiberHandle) {
    let captured = Arc::new(Mutex::new(None));
    let sink = captured.clone();
    let register = Arc::new(Mutex::new(Some(register)));
    let fiber = root
        .inject("test.model-hooks", InjectSpec::none(), move |ctx| {
            let sink = sink.clone();
            let register = register.clone();
            async move {
                let register = register
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .take();
                if let Some(register) = register {
                    register(&ctx)?;
                }
                *sink.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) =
                    Some(ctx.context().clone());
                Ok::<_, io::Error>(())
            }
        })
        .await
        .unwrap();
    let context = captured
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
        .expect("hook fiber context");
    (Arc::new(crate::hooks::ModelHookBus::new(context)), fiber)
}

/// 用本地 HTTP 上游构造真实提供者，并显式绑定 hook 入口。
fn provider(address: SocketAddr, bus: Arc<crate::hooks::ModelHookBus>) -> HttpsModelProvider {
    let gateway = HttpsModelGateway::with_profile_and_http_policy(
        &format!("http://{address}/v1"),
        "fixture",
        HttpsModelProtocol::OpenAiChat.profile(),
        HttpsCodecRegistry::builtins(),
        true,
    )
    .unwrap();
    let mut provider = gateway.model("chat".into()).unwrap();
    provider.hooks = Some(bus);
    provider
}

pub(super) fn structured_call() -> AdapterCall {
    AdapterCall {
        messages: vec![AdapterMessage {
            role: Role::User,
            content: MessageContent::Text("hi".into()),
        }],
        system: Vec::new(),
        tools: Vec::new(),
        metadata: CallMetadata::default(),
        purpose: CallPurpose::Primary,
        budget: None,
        task_budget: None,
        signal: CancellationToken::new(),
    }
}

fn action_text(action: &ModelAction) -> &str {
    match action {
        ModelAction::Final(text) => text,
        ModelAction::TextTool(_) => "",
    }
}

fn sse_frames(content: &str) -> Vec<Result<Event, Infallible>> {
    vec![
        Ok(Event::default()
            .data(json!({"choices":[{"index":0,"delta":{"content":content}}]}).to_string())),
        Ok(Event::default().data(
            json!({
                "choices":[{"index":0,"delta":{},"finish_reason":"stop"}],
                "usage":{"prompt_tokens":3,"completion_tokens":1,"total_tokens":4}
            })
            .to_string(),
        )),
        Ok(Event::default().data("[DONE]")),
    ]
}

#[tokio::test]
async fn structured_stream_hooks_rewrite_request_chunk_block_usage_and_reply() {
    let started = Arc::new(AtomicUsize::new(0));
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let headers = Arc::new(Mutex::new(Vec::new()));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let seen_bodies = bodies.clone();
    let seen_headers = headers.clone();
    let router = Router::new().route(
        "/v1/chat/completions",
        post(move |request_headers: HeaderMap, body: Bytes| {
            let bodies = seen_bodies.clone();
            let seen_headers = seen_headers.clone();
            async move {
                seen_headers
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .push(
                        request_headers
                            .get("x-hook")
                            .map(|value| value.to_str().unwrap().to_owned()),
                    );
                bodies
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .push(body.to_vec());
                Sse::new(stream::iter(sse_frames("hello"))).into_response()
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let started_hook = started.clone();
    let (bus, _fiber) = mount_hooks(&root, move |ctx| {
        let started = started_hook.clone();
        ctx.on(Listener::<ModelRequestStartedEvent>::observer(
            move |_, _args| {
                let started = started.clone();
                async move {
                    started.fetch_add(1, Ordering::AcqRel);
                    Ok(())
                }
            },
        ))
        .map_err(io::Error::other)?;
        ctx.on(Listener::<ModelRequestBeforeEvent>::around(
            |_, mut args: ModelRequestBeforeArgs, next| {
                Box::pin(async move {
                    let metadata = &args.call.as_ref().unwrap().metadata;
                    assert_eq!(metadata.session_id.as_deref(), Some("session-a"));
                    assert_eq!(metadata.agent_id.as_deref(), Some("agent-a"));
                    args.request.body = b"hooked-body".to_vec();
                    args.request.headers.push(("x-hook".into(), "1".into()));
                    next.run(args).await
                })
            },
        ))
        .map_err(io::Error::other)?;
        ctx.on(Listener::<ModelChunkEvent>::around(
            |_, mut args: ModelChunkArgs, next| {
                Box::pin(async move {
                    if let ModelChunkView::TextDelta { text, .. } = &mut args.chunk {
                        text.push('!');
                    }
                    next.run(args).await
                })
            },
        ))
        .map_err(io::Error::other)?;
        ctx.on(Listener::<ModelBlockEvent>::around(
            |_, mut args: ModelBlockArgs, next| {
                Box::pin(async move {
                    if let ContentBlock::Text { text, .. } = &mut args.block {
                        *text = "block".into();
                    }
                    next.run(args).await
                })
            },
        ))
        .map_err(io::Error::other)?;
        ctx.on(Listener::<ModelUsageEvent>::around(
            |_, mut args: ModelUsageArgs, next| {
                Box::pin(async move {
                    args.usage.input_tokens = 999_u64;
                    next.run(args).await
                })
            },
        ))
        .map_err(io::Error::other)?;
        ctx.on(Listener::<ModelRequestFinishedEvent>::around(
            |_, mut args: cac_llm_contracts::ModelRequestFinishedArgs, next| {
                Box::pin(async move {
                    args.reply.content = vec![ContentBlock::Text {
                        text: "final".into(),
                        citations: None,
                        cache_control: None,
                    }];
                    next.run(args).await
                })
            },
        ))
        .map_err(io::Error::other)?;
        Ok(())
    })
    .await;

    let provider = provider(address, bus);
    let mut call = structured_call();
    call.metadata.agent_id = Some("agent-a".into());
    let mut ctx = context();
    ctx.session_id = Some("session-a".into());
    let chunks: Vec<_> = provider
        .stream_structured(call, ctx, 64)
        .unwrap()
        .collect()
        .await;
    assert!(
        chunks
            .iter()
            .any(|chunk| matches!(chunk, Chunk::TextDelta { text, .. } if text == "hello!")),
        "{chunks:?}"
    );
    assert!(
        chunks
            .iter()
            .any(|chunk| matches!(chunk, Chunk::Usage(usage) if usage.input_tokens == 999)),
        "{chunks:?}"
    );
    let Some(Chunk::Finish(Ok(reply))) = chunks.last() else {
        panic!("expected a successful terminal: {chunks:?}");
    };
    assert!(
        matches!(reply.content.as_slice(), [ContentBlock::Text { text, .. }] if text == "final")
    );
    assert_eq!(headers.lock().unwrap().as_slice(), [Some("1".to_owned())]);
    assert_eq!(
        bodies.lock().unwrap().as_slice()[0],
        b"hooked-body".to_vec()
    );
    assert_eq!(started.load(Ordering::Acquire), 1);
    server.abort();
}

#[tokio::test]
async fn before_hook_blocks_the_request_with_a_custom_error() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (bus, _fiber) = mount_hooks(&root, move |ctx| {
        ctx.on(Listener::<ModelRequestBeforeEvent>::around(
            |_, _args: ModelRequestBeforeArgs, _next| {
                Box::pin(async move {
                    Ok(ModelRequestBeforeOutput {
                        abort: false,
                        error: Some(ModelHookError::new("BLOCKED_BY_HOOK", "denied by policy")),
                        request: None,
                        call: None,
                    })
                })
            },
        ))
        .map_err(io::Error::other)?;
        Ok(())
    })
    .await;
    let provider = provider("127.0.0.1:9".parse().unwrap(), bus);
    let chunks: Vec<_> = provider
        .stream_structured(structured_call(), context(), 64)
        .unwrap()
        .collect()
        .await;
    let Some(Chunk::Finish(Err(failure))) = chunks.last() else {
        panic!("expected a terminal failure: {chunks:?}");
    };
    assert_eq!(failure.category, ErrorCategory::Unavailable);
    assert_eq!(failure.error_code.as_deref(), Some("BLOCKED_BY_HOOK"));
    assert_eq!(failure.raw_error.as_deref(), Some("denied by policy"));
}

#[tokio::test]
async fn failed_hook_rewrites_the_request_body_and_retries() {
    assert_failed_hook_retries(false, None, http::StatusCode::INTERNAL_SERVER_ERROR).await;
}

#[tokio::test]
async fn failed_hook_with_agent_preference_counts_each_attempt_once() {
    assert_failed_hook_retries(true, None, http::StatusCode::INTERNAL_SERVER_ERROR).await;
}

#[tokio::test]
async fn custom_hook_retry_obeys_the_shared_budget_even_without_agent_preferences() {
    assert_failed_hook_retries(false, Some(0), http::StatusCode::INTERNAL_SERVER_ERROR).await;
    assert_failed_hook_retries(false, Some(1), http::StatusCode::INTERNAL_SERVER_ERROR).await;
}

#[tokio::test]
async fn timeout_does_not_consume_the_shared_hook_retry_budget() {
    assert_failed_hook_retries(false, Some(1), http::StatusCode::GATEWAY_TIMEOUT).await;
}

async fn assert_failed_hook_retries(
    with_agent_preference: bool,
    retries: Option<u32>,
    status: http::StatusCode,
) {
    let started = Arc::new(AtomicUsize::new(0));
    let retried = Arc::new(AtomicUsize::new(0));
    let calls = Arc::new(AtomicUsize::new(0));
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let seen_bodies = bodies.clone();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let router = Router::new().route(
        "/v1/chat/completions",
        post(move |body: Bytes| {
            let calls = calls.clone();
            let bodies = seen_bodies.clone();
            async move {
                bodies
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .push(body.to_vec());
                if calls.fetch_add(1, Ordering::AcqRel) == 0 {
                    return (status, "boom").into_response();
                }
                Sse::new(stream::iter(sse_frames("ok"))).into_response()
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let started_hook = started.clone();
    let retried_hook = retried.clone();
    let (bus, _fiber) = mount_hooks(&root, move |ctx| {
        let started = started_hook.clone();
        ctx.on(Listener::<ModelRequestStartedEvent>::observer(
            move |_, _args| {
                let started = started.clone();
                async move {
                    started.fetch_add(1, Ordering::AcqRel);
                    Ok(())
                }
            },
        ))
        .map_err(io::Error::other)?;
        let retried = retried_hook.clone();
        ctx.on(Listener::<ModelRequestRetriedEvent>::observer(
            move |_, _args| {
                let retried = retried.clone();
                async move {
                    retried.fetch_add(1, Ordering::AcqRel);
                    Ok(())
                }
            },
        ))
        .map_err(io::Error::other)?;
        ctx.on(Listener::<ModelRequestFailedEvent>::around(
            |_, args: cac_llm_contracts::ModelRequestFailedArgs, next| {
                Box::pin(async move {
                    if args.attempt == 1 {
                        let mut request = args.request.clone();
                        request.body = b"retried-body".to_vec();
                        return Ok(ModelRequestFailedOutput {
                            retry: Some(request),
                            ..Default::default()
                        });
                    }
                    next.run(args).await
                })
            },
        ))
        .map_err(io::Error::other)?;
        Ok(())
    })
    .await;
    let provider = provider(address, bus);
    use cac_llm_contracts::request_log::{AttemptEvent, AttemptObserver, with_attempt_observer};
    let (send, recv) = std::sync::mpsc::channel();
    let observer: AttemptObserver = Arc::new(move |event| match event {
        AttemptEvent::RetryScheduled(retry) => send.send(Some(retry)).unwrap(),
        AttemptEvent::Start => send.send(None).unwrap(),
        _ => {}
    });
    let mut context = context();
    context.set_model_max_attempts(std::num::NonZeroU32::new(3).unwrap());
    let preference = with_agent_preference.then(|| {
        crate::reasoning_policy::AgentPreference::apply(
            &context,
            &core_contracts::ModelRef {
                provider_id: None,
                model_id: "chat".into(),
            },
            None,
            &mut model_access_contracts::inference::CallControls::default(),
            None,
            model_access_contracts::inference::EffortValue("high".into()),
        )
    });
    context.set_model_route_check(|| true);
    let budget = retries.map(agent_model_inference_support::RetryBudget::new);
    let open = || {
        provider
            .stream_structured(structured_call(), context, 64)
            .unwrap()
    };
    let source = match &budget {
        Some(budget) => budget.open(open),
        None => open(),
    };
    let source = crate::reasoning_policy::scope_stream(preference, source);
    let chunks: Vec<_> = with_attempt_observer(observer, source.collect()).await;
    if status == http::StatusCode::GATEWAY_TIMEOUT {
        assert!(
            matches!(chunks.last(), Some(Chunk::Finish(Err(e))) if e.category == core_contracts::ErrorCategory::Timeout)
        );
        assert_eq!(budget.unwrap().remaining(), 1);
        assert_eq!(retried.load(Ordering::Acquire), 0);
        assert_eq!(bodies.lock().unwrap().len(), 1);
        assert!(recv.try_recv().is_err());
        server.abort();
        return;
    }
    if let Some(budget) = budget {
        assert_eq!(budget.remaining(), 0);
    }
    if retries == Some(0) {
        assert!(matches!(chunks.last(), Some(Chunk::Finish(Err(_)))));
        assert_eq!(bodies.lock().unwrap().len(), 1);
        assert!(recv.try_recv().is_err());
        server.abort();
        return;
    }
    let Some(retry) = recv.try_recv().unwrap() else {
        panic!("missing retry decision")
    };
    assert_eq!(retry.retry_number, 1);
    assert!(retry.delay.is_zero());
    assert!(matches!(recv.try_recv(), Ok(None)));
    assert!(recv.try_recv().is_err());
    let Some(Chunk::Finish(Ok(reply))) = chunks.last() else {
        panic!("expected the retried attempt to succeed: {chunks:?}");
    };
    assert!(matches!(reply.content.as_slice(), [ContentBlock::Text { text, .. }] if text == "ok"));
    assert_eq!(
        bodies.lock().unwrap().as_slice()[1],
        b"retried-body".to_vec()
    );
    assert_eq!(started.load(Ordering::Acquire), 2);
    assert_eq!(retried.load(Ordering::Acquire), 1);
    server.abort();
}

#[tokio::test]
async fn chunk_hook_can_cancel_the_running_request() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let router =
        Router::new().route(
            "/v1/chat/completions",
            post(|_body: Bytes| async move {
                Sse::new(stream::iter(sse_frames("first"))).into_response()
            }),
        );
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (bus, _fiber) = mount_hooks(&root, |ctx| {
        ctx.on(Listener::<ModelChunkEvent>::around(
            |_, args: ModelChunkArgs, next| {
                Box::pin(async move {
                    if matches!(args.chunk, ModelChunkView::TextDelta { .. }) {
                        args.cancellation.cancel();
                    }
                    next.run(args).await
                })
            },
        ))
        .map_err(io::Error::other)?;
        Ok(())
    })
    .await;
    let provider = provider(address, bus);
    let chunks: Vec<_> = provider
        .stream_structured(structured_call(), context(), 64)
        .unwrap()
        .collect()
        .await;
    assert!(
        matches!(
            chunks.last(),
            Some(Chunk::Finish(Err(failure))) if failure.category == ErrorCategory::Cancelled
        ),
        "{chunks:?}"
    );
    server.abort();
}

#[tokio::test]
async fn kernel_path_also_runs_request_and_chunk_hooks() {
    let headers = Arc::new(Mutex::new(Vec::new()));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let seen_headers = headers.clone();
    let router = Router::new().route(
        "/v1/chat/completions",
        post(move |request_headers: HeaderMap, _body: Bytes| {
            let seen_headers = seen_headers.clone();
            async move {
                seen_headers
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .push(
                        request_headers
                            .get("x-hook")
                            .map(|value| value.to_str().unwrap().to_owned()),
                    );
                Sse::new(stream::iter(sse_frames("hello"))).into_response()
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (bus, _fiber) = mount_hooks(&root, |ctx| {
        ctx.on(Listener::<ModelRequestBeforeEvent>::around(
            |_, mut args: ModelRequestBeforeArgs, next| {
                Box::pin(async move {
                    args.request.headers.push(("x-hook".into(), "1".into()));
                    next.run(args).await
                })
            },
        ))
        .map_err(io::Error::other)?;
        ctx.on(Listener::<ModelChunkEvent>::around(
            |_, mut args: ModelChunkArgs, next| {
                Box::pin(async move {
                    if let ModelChunkView::TextDelta { text, .. } = &mut args.chunk {
                        text.push('!');
                    }
                    next.run(args).await
                })
            },
        ))
        .map_err(io::Error::other)?;
        Ok(())
    })
    .await;
    let provider = provider(address, bus);
    let messages = [KernelMessage::User("hi".into())];
    let chunks: Vec<_> = ModelAdapter::stream(
        &provider,
        KernelModelRequest {
            messages: &messages,
            remaining_tokens: 64,
            remaining_cost_micros: 0,
        },
        context(),
    )
    .collect()
    .await;
    assert!(
        chunks
            .iter()
            .any(|chunk| matches!(chunk, ModelChunk::TextDelta { text, .. } if text == "hello!")),
        "{chunks:?}"
    );
    assert!(
        chunks.iter().any(|chunk| matches!(chunk, ModelChunk::Finish(Ok(reply)) if action_text(&reply.action) == "hello")),
        "{chunks:?}"
    );
    assert_eq!(headers.lock().unwrap().as_slice(), [Some("1".to_owned())]);
    server.abort();
}

/// 只透传、不改写结果的失败监听（inspector 就是这一种）不能让调用方丢失失败细节。
#[tokio::test]
async fn pass_through_failed_hook_keeps_the_context_window_detail() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let router = Router::new().route(
        "/v1/chat/completions",
        post(|| async {
            (
                http::StatusCode::PAYLOAD_TOO_LARGE,
                axum::Json(json!({
                    "error": {
                        "message": "too long",
                        "type": "invalid_request_error",
                        "param": null,
                        "code": "context_length_exceeded"
                    }
                })),
            )
                .into_response()
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (bus, _fiber) = mount_hooks(&root, |ctx| {
        ctx.on(Listener::<ModelRequestFailedEvent>::around(
            |_, args: cac_llm_contracts::ModelRequestFailedArgs, next| {
                Box::pin(async move { next.run(args).await })
            },
        ))
        .map(|_| ())
        .map_err(io::Error::other)
    })
    .await;
    let provider = provider(address, bus);
    let messages = [KernelMessage::User("hi".into())];
    let chunks: Vec<_> = ModelAdapter::stream(
        &provider,
        KernelModelRequest {
            messages: &messages,
            remaining_tokens: 64,
            remaining_cost_micros: 0,
        },
        context(),
    )
    .collect()
    .await;
    let Some(ModelChunk::Finish(Err(failure))) = chunks.into_iter().last() else {
        panic!("expected the upstream 413 to fail the call");
    };
    assert_eq!(
        failure.detail(),
        Some(core_contracts::ModelFailureDetail::ContextWindowExceeded)
    );
    server.abort();
}
