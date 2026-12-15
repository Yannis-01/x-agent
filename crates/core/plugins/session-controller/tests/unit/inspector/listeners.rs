//! Runtime notifications reach the network store through the registered listeners.

use super::mount;
use crate::inspector::capture::NetworkStore;
use agent_runtime_contracts::execution_and_scheduling::RunId;
use agent_runtime_contracts::services::execution_and_scheduling::events as ev;
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Runtime};
use core_contracts::structured_model::{AdapterMessage, MessageContent, Role, SystemBlock};
use core_contracts::{ModelRef, RequestId, SessionId, TurnId};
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
