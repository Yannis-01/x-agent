//! Runtime notifications reach the network store through the registered listeners.

use super::mount;
use crate::inspector::capture::NetworkStore;
use agent_runtime_contracts::execution_and_scheduling::RunId;
use agent_runtime_contracts::services::execution_and_scheduling::events as ev;
use cac_llm_contracts::{
    ModelFailureView, ModelRequestFailedArgs, ModelRequestFailedEvent, ModelRequestFailedOutput,
    ModelRequestStartedArgs, ModelRequestStartedEvent, ModelRequestView,
};
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Runtime};
use core_contracts::structured_model::{AdapterMessage, MessageContent, Role, SystemBlock};
use core_contracts::{CancellationToken, ErrorCategory, ModelRef, RequestId, SessionId, TurnId};
use model_access_contracts::inference::{AdapterCall, CallPurpose};
use std::{convert::Infallible, io, sync::Arc};

struct CapturePlugin;

impl Plugin for CapturePlugin {
    type Config = Arc<NetworkStore>;
    type Input = Arc<NetworkStore>;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "inspector-capture-test"
    }

    fn prepare(&self, store: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(store)
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, context: PluginRunContext, store: &Self::Input) -> io::Result<()> {
        mount(&context, Arc::clone(store))
    }
}

fn envelope<T>(properties: T) -> ev::EventEnvelope<T> {
    ev::EventEnvelope {
        uuid: "event-1".to_owned(),
        r#type: String::new(),
        visibility: ev::EventVisibility::Internal,
        timestamp: "2026-01-01T00:00:00.000Z".to_owned(),
        source: None,
        session_id: Some("session-1".to_owned()),
        workspace: None,
        properties,
        meta: Default::default(),
        version: String::new(),
    }
}

fn model_ref() -> ModelRef {
    ModelRef {
        provider_id: Some("provider-1".to_owned()),
        model_id: "model-1".to_owned(),
    }
}

fn wire_request(body: &[u8]) -> ModelRequestView {
    ModelRequestView {
        method: "POST".to_owned(),
        path: "/v1/chat/completions".to_owned(),
        query: None,
        headers: vec![("content-type".to_owned(), "application/json".to_owned())],
        body: body.to_vec(),
        streaming: true,
    }
}

fn upstream_failure() -> ModelFailureView {
    ModelFailureView {
        category: ErrorCategory::PermissionDenied,
        usage: None,
        retry_after: None,
        limit_kind: None,
        retry_advice: None,
        switch_requested: false,
        withheld: None,
        error_code: Some("invalid_api_key".to_owned()),
        upstream_error_code: None,
        recovery_hint: None,
        status_code: Some(401u16),
        headers: Vec::new(),
        raw_error: Some("denied".to_owned()),
    }
}

/// UT for model service events reaching the store through the runtime.
///
/// # Brief
/// Emit `model-request/started` and run the `model-request/failed` waterfall
/// for the same request; the store holds one `failed` attempt with status 401.
#[tokio::test]
async fn ut_model_service_events_reach_the_store() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let store = Arc::new(NetworkStore::with_capacity(4usize));
    ctx.plugin(CapturePlugin, Arc::clone(&store)).await.unwrap();
    let model = model_ref();
    let request = wire_request(br#"{"model":"m"}"#);
    ctx.emit::<ModelRequestStartedEvent>(ModelRequestStartedArgs {
        model: model.clone(),
        attempt: 1u32,
        request: request.clone(),
        cancellation: CancellationToken::default(),
    })
    .unwrap();
    ctx.waterfall::<ModelRequestFailedEvent, _, _>(
        ModelRequestFailedArgs {
            model: model.clone(),
            purpose: CallPurpose::Primary,
            attempt: 1u32,
            request: request.clone(),
            call: None,
            failure: upstream_failure(),
            cancellation: CancellationToken::default(),
        },
        |args| async move {
            Ok(ModelRequestFailedOutput {
                failure: Some(args.failure),
                ..Default::default()
            })
        },
    )
    .await
    .unwrap();

    let (total, summaries) = store.summaries("", 10usize);
    assert_eq!(total, 1usize);
    assert_eq!(summaries[0].kind, "attempt");
    assert_eq!(summaries[0].state, "failed");
    assert_eq!(summaries[0].status_code, Some(401u16));
    assert_eq!(summaries[0].url, "/v1/chat/completions");
}

/// UT for waterfall decisions passing through the inspector untouched.
///
/// # Brief
/// Run the `model-request/failed` waterfall twice, once with a downstream
/// `retry` and once with a downstream `retry_call`; both returned decisions
/// are the downstream ones and both attempts are flagged as retried.
#[tokio::test]
async fn ut_waterfall_decisions_pass_through() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let store = Arc::new(NetworkStore::with_capacity(4usize));
    ctx.plugin(CapturePlugin, Arc::clone(&store)).await.unwrap();
    let model = model_ref();
    let retry = wire_request(br#"{"model":"retry"}"#);
    let retry_call = Arc::new(AdapterCall {
        messages: Vec::new(),
        system: Vec::new(),
        tools: Vec::new(),
        metadata: Default::default(),
        purpose: CallPurpose::Primary,
        budget: None,
        task_budget: None,
        signal: CancellationToken::default(),
    });
    for body in [retry.body.as_slice(), &b"second call"[..]] {
        let request = wire_request(body);
        let retry_call = Arc::clone(&retry_call);
        ctx.emit::<ModelRequestStartedEvent>(ModelRequestStartedArgs {
            model: model.clone(),
            attempt: 1u32,
            request: request.clone(),
            cancellation: CancellationToken::default(),
        })
        .unwrap();
        let uses_retry = body == retry.body.as_slice();
        let output = ctx
            .waterfall::<ModelRequestFailedEvent, _, _>(
                ModelRequestFailedArgs {
                    model: model.clone(),
                    purpose: CallPurpose::Primary,
                    attempt: 1u32,
                    request,
                    call: None,
                    failure: upstream_failure(),
                    cancellation: CancellationToken::default(),
                },
                move |args| {
                    let retry_call = Arc::clone(&retry_call);
                    async move {
                        Ok(ModelRequestFailedOutput {
                            retry: uses_retry.then(|| args.request.clone()),
                            retry_call: (!uses_retry).then(|| (*retry_call).clone()),
                            ..Default::default()
                        })
                    }
                },
            )
            .await
            .unwrap();

        assert_eq!(output.retry.is_some(), uses_retry);
        assert_eq!(output.retry_call.is_some(), !uses_retry);
    }

    let (_, summaries) = store.summaries("", 10usize);
    assert_eq!(summaries.len(), 2usize);
    assert!(summaries.iter().all(|summary| summary.retried));
}

#[tokio::test]
async fn notification_events_update_the_record() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let store = Arc::new(NetworkStore::with_capacity(4));
    ctx.plugin(CapturePlugin, Arc::clone(&store)).await.unwrap();
    let session = SessionId::new("session-1");
    let run = RunId::new("run-1");
    let turn = TurnId::new("turn-1");
    ctx.waterfall::<ev::LoopLlmRequestPreWaterfall, _, _>(
        ev::LoopLlmRequestPreArgs {
            session_id: session.clone(),
            run_id: run.clone(),
            turn_id: turn.clone(),
            request: ev::LoopLlmRequestView {
                request_id: RequestId::new("request-1"),
                query_source: "user".to_owned(),
                model: Some(ModelRef {
                    provider_id: Some("provider-1".to_owned()),
                    model_id: "model-1".to_owned(),
                }),
                system_prompt: vec![SystemBlock {
                    text: "system-prompt".to_owned(),
                    cache_control: None,
                }],
                messages: vec![AdapterMessage {
                    role: Role::User,
                    content: MessageContent::Text("hello".to_owned()),
                }],
                tools: Vec::new(),
                options: ev::LoopLlmOptions {
                    max_output_tokens: Some(100),
                },
            },
        },
        |args| async move {
            Ok(ev::LoopLlmRequestPreOutput {
                abort: false,
                error: None,
                request: Some(args.request),
            })
        },
    )
    .await
    .unwrap();
    ctx.emit::<ev::LlmReplyStartedEvent>(envelope(ev::LlmReplyStarted {
        session_id: session.clone(),
        run_id: run.clone(),
        turn_id: turn.clone(),
        message_id: "message-1".to_owned(),
        provider_id: "provider-1".to_owned(),
        model_id: "model-1".to_owned(),
        mode: "stream".to_owned(),
    }))
    .unwrap();
    ctx.emit::<ev::LlmChunkReceivedEvent>(envelope(ev::LlmChunkReceived {
        session_id: session.clone(),
        run_id: run.clone(),
        turn_id: turn.clone(),
        message_id: "message-1".to_owned(),
        part_id: "part_0".to_owned(),
        field: ev::LlmChunkField::Text,
        chunk: "answer".to_owned(),
        // MessageDisplay 变换缺席：保留原始增量。
        display_delta: None,
    }))
    .unwrap();
    ctx.emit::<ev::LlmBlockReceivedEvent>(envelope(ev::LlmBlockReceived {
        session_id: session.clone(),
        run_id: run.clone(),
        turn_id: turn.clone(),
        block: ev::LlmBlock {
            message_id: "message-1".to_owned(),
            part_id: "part_0".to_owned(),
            started_at_ms: 1,
            ended_at_ms: Some(2),
            content: ev::LlmBlockContent::Text {
                text: "answer".to_owned(),
            },
        },
    }))
    .unwrap();
    ctx.emit::<ev::LlmReplyCompletedEvent>(envelope(ev::LlmReplyCompleted {
        session_id: session,
        run_id: run,
        turn_id: turn,
        message_id: "message-1".to_owned(),
        provider_id: "provider-1".to_owned(),
        model_id: "model-1".to_owned(),
        mode: "stream".to_owned(),
        created_at_ms: 3,
        outcome: ev::LlmReplyOutcome::Completed,
    }))
    .unwrap();

    let (_, summaries) = store.summaries("", 10);
    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0].state, "completed");
    let detail = store.detail(1).expect("detail exists");
    assert_eq!(detail["pretty"]["content"], "answer");
    assert!(
        detail["record"]["requestBody"]
            .as_str()
            .is_some_and(|body| body.contains("system-prompt") && body.contains("hello"))
    );
}
