//! 从真实插件挂载路径验证原生流和兼容事件的顺序与一致性。

use codeagent_plugin_cac_llm::CacLlmPlugin;
use cordis_plugin_sdk::sdk::PropertyContextExt as _;
use cordis_plugin_sdk::{FiberHandle, PreparedPlugin, Runtime};
use core_contracts::ModelRef;
use core_contracts::{
    CallContext, CallMetadata, ErrorCategory, KernelModelProvider, KernelModelRequest,
    LegacyModelEvent, LegacyModelEventSink, ModelAction, ModelAdapter, ModelAdapterIdentity,
    ModelChunk, ModelChunkStream, ModelContentBlock, ModelFailure, ModelFailureDetail,
    ModelProviderInfo, ModelReply, ModelStreamHeader, ModelUsage, TextOperation,
    TextProviderIdentity, TextToolCall, TransientUpdate,
};
use futures_util::{StreamExt, stream};
use model_access_contracts::services::{AdapterHandle, LlmRuntime};
use serde_json::{Value, json};
use std::{
    future::Future,
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::runtime::Handle;

const USAGE: ModelUsage = ModelUsage {
    input_tokens: 5,
    output_tokens: 2,
    cached_input_tokens: 0,
    cost_micros: 7,
};

#[derive(Clone, Copy)]
enum Response {
    Text,
    DeltasOnly,
    Terminal,
    Tool,
    Interrupted,
    InterruptedBeforeContent,
    Empty,
}

struct Fixture {
    response: Response,
    calls: Arc<AtomicUsize>,
}

impl ModelAdapter for Fixture {
    fn identity(&self) -> ModelAdapterIdentity {
        ModelAdapterIdentity {
            approval: Some(TextProviderIdentity {
                plugin_id: "fixture".into(),
                plugin_version: "1".into(),
                config_digest: [1; 32],
            }),
            ..ModelAdapterIdentity::default()
        }
    }

    fn stream<'a>(
        &'a self,
        _request: KernelModelRequest<'a>,
        _context: CallContext,
    ) -> ModelChunkStream<'a> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        let mut chunks = vec![ModelChunk::BlockStart(ModelStreamHeader {
            message_id: Some("upstream-message".into()),
            model_id: Some("upstream-model".into()),
        })];
        let (block, action) = match self.response {
            Response::Text => {
                chunks.extend([text_delta("3"), text_delta("91")]);
                (
                    ModelContentBlock::Text { text: "391".into() },
                    ModelAction::Final("391".into()),
                )
            }
            Response::DeltasOnly => {
                chunks.extend([
                    text_delta("前"),
                    ModelChunk::TextDelta {
                        block_index: 1,
                        text: "中".into(),
                    },
                    ModelChunk::Finish(Ok(ModelReply {
                        action: ModelAction::Final("前中后".into()),
                        usage: USAGE,
                    })),
                ]);
                return Box::pin(stream::iter(chunks));
            }
            Response::Terminal => {
                return Box::pin(stream::iter([ModelChunk::Finish(Ok(ModelReply {
                    action: ModelAction::Final("terminal text".into()),
                    usage: USAGE,
                }))]));
            }
            Response::Tool => (
                ModelContentBlock::ToolUse {
                    id: "tool-1".into(),
                    name: "uppercase".into(),
                    input: json!({"text":"ready"}),
                },
                ModelAction::TextTool(TextToolCall {
                    call_id: "tool-1".into(),
                    operation: TextOperation::Uppercase,
                    text: "ready".into(),
                }),
            ),
            Response::Interrupted => {
                chunks.push(text_delta("3"));
                chunks.push(ModelChunk::Finish(Err(ErrorCategory::Unavailable.into())));
                return Box::pin(stream::iter(chunks));
            }
            Response::InterruptedBeforeContent | Response::Empty => {
                chunks.extend([
                    text_delta(""),
                    ModelChunk::BlockCompleted {
                        block_index: 0,
                        block: ModelContentBlock::Text {
                            text: String::new(),
                        },
                        validated_usage: None,
                    },
                ]);
                let result = match self.response {
                    Response::Empty => Ok(ModelReply {
                        action: ModelAction::Final(String::new()),
                        usage: USAGE,
                    }),
                    _ => Err(ModelFailure::from_detail(ModelFailureDetail::Truncated)
                        .with_usage(Some(USAGE))),
                };
                chunks.push(ModelChunk::Finish(result));
                return Box::pin(stream::iter(chunks));
            }
        };
        chunks.extend([
            ModelChunk::BlockCompleted {
                block_index: 0,
                block,
                validated_usage: Some(USAGE),
            },
            ModelChunk::Finish(Ok(ModelReply {
                action,
                usage: USAGE,
            })),
        ]);
        Box::pin(stream::iter(chunks))
    }
}

fn text_delta(text: &str) -> ModelChunk {
    ModelChunk::TextDelta {
        block_index: 0,
        text: text.into(),
    }
}

struct Mounted {
    _runtime: Runtime,
    _fiber: FiberHandle,
    _registration: AdapterHandle,
    models: Arc<LlmRuntime>,
    model: ModelRef,
    calls: Arc<AtomicUsize>,
}

async fn mount(response: Response) -> Mounted {
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let model = ModelRef {
        provider_id: "fixture".into(),
        model_id: "selected-model".into(),
    };
    let fiber = context
        .spawn(PreparedPlugin::prepare(CacLlmPlugin, model.clone()).unwrap())
        .await
        .unwrap();
    let models = context
        .reflect()
        .get::<LlmRuntime>(cordis_plugin_sdk::ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let adapter: Arc<dyn ModelAdapter> = Arc::new(Fixture {
        response,
        calls: calls.clone(),
    });
    let registration = models
        .register_adapter(
            ModelProviderInfo {
                id: model.provider_id.clone(),
                name: "Fixture".into(),
                models: vec![model.model_id.clone()],
                default_model: model.model_id.clone(),
            },
            [(model.model_id.clone(), adapter)].into(),
        )
        .unwrap();
    Mounted {
        _runtime: runtime,
        _fiber: fiber,
        _registration: registration,
        models,
        model,
        calls,
    }
}

#[derive(Default)]
struct RecordingSink(Mutex<Vec<Vec<LegacyModelEvent>>>);

impl LegacyModelEventSink for RecordingSink {
    fn publish_batch(
        &self,
        events: Vec<LegacyModelEvent>,
    ) -> Pin<Box<dyn Future<Output = Result<(), ModelFailure>> + Send + '_>> {
        Box::pin(async move {
            self.0.lock().unwrap().push(events);
            Ok(())
        })
    }
}

fn stream_event(value: &LegacyModelEvent) -> &Value {
    match value {
        LegacyModelEvent::StreamEvent { event } => event,
        LegacyModelEvent::Assistant { .. } => panic!("expected stream event"),
    }
}

fn event_type(value: &LegacyModelEvent) -> &str {
    match value {
        LegacyModelEvent::StreamEvent { event } => event["type"].as_str().unwrap(),
        LegacyModelEvent::Assistant { .. } => "assistant",
    }
}

fn request() -> KernelModelRequest<'static> {
    KernelModelRequest {
        messages: &[],
        remaining_tokens: 64,
        remaining_cost_micros: 100,
    }
}

fn context(sink: Option<Arc<dyn LegacyModelEventSink>>) -> CallContext {
    let mut context = CallContext::new(
        "request".into(),
        "trace".into(),
        Instant::now() + Duration::from_secs(10),
        "owner".into(),
    );
    if let Some(sink) = sink {
        context.set_model_call_metadata(CallMetadata {
            legacy_event_sink: Some(sink),
        });
    }
    context
}

#[tokio::test]
async fn text_stream_projects_one_assistant_before_its_stop() {
    let mounted = mount(Response::Text).await;
    let sink = Arc::new(RecordingSink::default());
    let mut prepared = mounted.models.bind_model(&mounted.model).unwrap();
    let chunks: Vec<_> = prepared
        .dispatch_chunks(request(), context(Some(sink.clone())))
        .unwrap()
        .collect()
        .await;
    let [
        ModelChunk::BlockStart(_),
        ModelChunk::TextDelta {
            block_index: 0,
            text: first,
        },
        ModelChunk::TextDelta {
            block_index: 0,
            text: second,
        },
        ModelChunk::BlockCompleted {
            block_index: 0,
            block: ModelContentBlock::Text { text },
            ..
        },
        ModelChunk::Finish(Ok(reply)),
    ] = chunks.as_slice()
    else {
        panic!("unexpected native chunks: {chunks:?}");
    };
    assert_eq!(
        [first.as_str(), second.as_str(), text.as_str()],
        ["3", "91", "391"]
    );
    assert_eq!(reply.usage, USAGE);
    assert!(matches!(&reply.action, ModelAction::Final(final_text) if final_text == text));
    assert_eq!(mounted.calls.load(Ordering::Relaxed), 1);

    let batches = sink.0.lock().unwrap();
    assert_eq!(
        batches[0].iter().map(event_type).collect::<Vec<_>>(),
        [
            "message_start",
            "content_block_start",
            "content_block_delta"
        ]
    );
    let events: Vec<_> = batches.iter().flatten().collect();
    assert_eq!(
        events
            .iter()
            .map(|event| event_type(event))
            .collect::<Vec<_>>(),
        [
            "message_start",
            "content_block_start",
            "content_block_delta",
            "content_block_delta",
            "assistant",
            "content_block_stop",
            "message_delta",
            "message_stop"
        ]
    );
    assert!(batches.iter().any(|batch| {
        batch.windows(2).any(|pair| {
            event_type(&pair[0]) == "assistant" && event_type(&pair[1]) == "content_block_stop"
        })
    }));
    let start = stream_event(events[0]);
    assert_eq!(start["message"]["id"], "upstream-message");
    assert_eq!(start["message"]["model"], "upstream-model");
    for (event, delta) in [(events[2], first), (events[3], second)] {
        let event = stream_event(event);
        assert_eq!(event["index"], 0);
        assert_eq!(event["delta"]["text"], delta.as_str());
    }
    let LegacyModelEvent::Assistant {
        message,
        error: None,
    } = events[4]
    else {
        panic!("expected successful assistant event");
    };
    assert_eq!(message["id"], start["message"]["id"]);
    assert_eq!(message["content"], json!([{"type": "text", "text": text}]));
    let stop = stream_event(events[5]);
    assert_eq!(stop["index"], 0);
    assert_eq!(stop["content_block"], message["content"][0]);
    let terminal = stream_event(events[6]);
    assert_eq!(terminal["delta"]["stop_reason"], "end_turn");
    assert_eq!(terminal["usage"]["output_tokens"], USAGE.output_tokens);
}

#[tokio::test]
async fn complete_keeps_one_preview_for_each_delta_with_or_without_projection() {
    let mounted = mount(Response::Text).await;
    let sink = Arc::new(RecordingSink::default());
    for legacy_sink in [None, Some(sink.clone() as Arc<dyn LegacyModelEventSink>)] {
        let tokens = Arc::new(Mutex::new(Vec::new()));
        let recorded = tokens.clone();
        let mut call = context(legacy_sink);
        call.set_transient_sink(move |update| {
            if let TransientUpdate::Token(text) = update {
                recorded.lock().unwrap().push(text.to_owned());
            }
        });
        let reply = mounted
            .models
            .resolve(&mounted.model)
            .unwrap()
            .complete(request(), call)
            .await
            .unwrap();
        assert_eq!(reply.usage, USAGE);
        assert!(matches!(reply.action, ModelAction::Final(text) if text == "391"));
        assert_eq!(*tokens.lock().unwrap(), ["3", "91"]);
    }
    assert_eq!(mounted.calls.load(Ordering::Relaxed), 2);
    assert_eq!(
        sink.0
            .lock()
            .unwrap()
            .iter()
            .flatten()
            .filter(|event| event_type(event) == "assistant")
            .count(),
        1
    );
}

#[tokio::test]
async fn interrupted_stream_cannot_project_a_successful_stop() {
    let mounted = mount(Response::Interrupted).await;
    let sink = Arc::new(RecordingSink::default());
    let failure = mounted
        .models
        .resolve(&mounted.model)
        .unwrap()
        .complete(request(), context(Some(sink.clone())))
        .await
        .unwrap_err();
    assert_eq!(failure.category, ErrorCategory::Unavailable);
    assert_eq!(mounted.calls.load(Ordering::Relaxed), 1);
    let batches = sink.0.lock().unwrap();
    assert_eq!(
        batches.iter().flatten().map(event_type).collect::<Vec<_>>(),
        [
            "message_start",
            "content_block_start",
            "content_block_delta",
            "assistant",
        ]
    );
    assert!(matches!(
        &batches[1][0],
        LegacyModelEvent::Assistant { error: Some(code), .. } if code == "unavailable"
    ));
}

#[tokio::test]
async fn interruption_before_content_only_projects_the_terminal_error() {
    let mounted = mount(Response::InterruptedBeforeContent).await;
    let sink = Arc::new(RecordingSink::default());
    let mut prepared = mounted.models.bind_model(&mounted.model).unwrap();
    let mut chunks = prepared
        .dispatch_chunks(request(), context(Some(sink.clone())))
        .unwrap();
    assert!(matches!(
        chunks.next().await,
        Some(ModelChunk::BlockStart(_))
    ));
    assert!(matches!(
        chunks.next().await,
        Some(ModelChunk::TextDelta { .. })
    ));
    assert!(matches!(
        chunks.next().await,
        Some(ModelChunk::BlockCompleted { .. })
    ));
    assert!(sink.0.lock().unwrap().is_empty());
    let Some(ModelChunk::Finish(Err(failure))) = chunks.next().await else {
        panic!("expected terminal failure");
    };
    assert!(chunks.next().await.is_none());
    assert_eq!(failure.public_code(), "truncated");
    assert_eq!(failure.usage, Some(USAGE));
    let batches = sink.0.lock().unwrap();
    let [batch] = batches.as_slice() else {
        panic!("expected one terminal batch");
    };
    let [
        LegacyModelEvent::Assistant {
            message,
            error: Some(code),
        },
    ] = batch.as_slice()
    else {
        panic!("expected one legacy error without a message_start");
    };
    assert_eq!(code, "truncated");
    assert_eq!(message["id"], "upstream-message");
    assert_eq!(message["content"], json!([]));
}

#[tokio::test]
async fn empty_success_flushes_one_terminal_batch_without_an_assistant_block() {
    let mounted = mount(Response::Empty).await;
    let sink = Arc::new(RecordingSink::default());
    let reply = mounted
        .models
        .resolve(&mounted.model)
        .unwrap()
        .complete(request(), context(Some(sink.clone())))
        .await
        .unwrap();
    assert_eq!(reply.usage, USAGE);
    let batches = sink.0.lock().unwrap();
    let [batch] = batches.as_slice() else {
        panic!("expected one terminal batch");
    };
    assert_eq!(
        batch.iter().map(event_type).collect::<Vec<_>>(),
        [
            "message_start",
            "content_block_start",
            "content_block_stop",
            "message_delta",
            "message_stop"
        ]
    );
    assert_eq!(
        stream_event(&batch[3])["usage"]["output_tokens"],
        USAGE.output_tokens
    );
}

#[tokio::test]
async fn cancellation_after_internal_header_does_not_publish_a_message_start() {
    let mounted = mount(Response::Text).await;
    let sink = Arc::new(RecordingSink::default());
    let call = context(Some(sink.clone()));
    let cancellation = call.cancellation_token.clone();
    let mut prepared = mounted.models.bind_model(&mounted.model).unwrap();
    let mut chunks = prepared.dispatch_chunks(request(), call).unwrap();
    assert!(matches!(
        chunks.next().await,
        Some(ModelChunk::BlockStart(_))
    ));
    cancellation.cancel();
    assert!(matches!(
        chunks.next().await,
        Some(ModelChunk::Finish(Err(failure))) if failure.category == ErrorCategory::Cancelled
    ));
    assert!(chunks.next().await.is_none());
    assert!(sink.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn tool_projection_uses_the_validated_tool_identity_and_parameters() {
    let mounted = mount(Response::Tool).await;
    let sink = Arc::new(RecordingSink::default());
    let reply = mounted
        .models
        .resolve(&mounted.model)
        .unwrap()
        .complete(request(), context(Some(sink.clone())))
        .await
        .unwrap();
    assert!(matches!(reply.action, ModelAction::TextTool(call) if call.call_id == "tool-1"));
    assert_eq!(mounted.calls.load(Ordering::Relaxed), 1);
    let batches = sink.0.lock().unwrap();
    let events: Vec<_> = batches.iter().flatten().collect();
    assert_eq!(
        events
            .iter()
            .map(|event| event_type(event))
            .collect::<Vec<_>>(),
        [
            "message_start",
            "content_block_start",
            "content_block_delta",
            "assistant",
            "content_block_stop",
            "message_delta",
            "message_stop"
        ]
    );
    let block_start = stream_event(events[1]);
    assert_eq!(block_start["index"], 0);
    assert_eq!(block_start["content_block"]["id"], "tool-1");
    assert_eq!(block_start["content_block"]["name"], "uppercase");
    let delta = stream_event(events[2]);
    assert_eq!(delta["index"], 0);
    assert_eq!(delta["delta"]["type"], "input_json_delta");
    let normalized_input: Value =
        serde_json::from_str(delta["delta"]["partial_json"].as_str().unwrap()).unwrap();
    assert_eq!(normalized_input, json!({"text":"ready"}));
    let LegacyModelEvent::Assistant {
        message,
        error: None,
    } = events[3]
    else {
        panic!("expected validated tool assistant event");
    };
    assert_eq!(message["content"][0]["id"], "tool-1");
    assert_eq!(message["content"][0]["input"], normalized_input);
    assert_eq!(
        stream_event(events[4])["content_block"],
        message["content"][0]
    );
    assert_eq!(stream_event(events[5])["delta"]["stop_reason"], "tool_use");
}

#[tokio::test]
async fn terminal_only_reply_projects_one_assistant_and_one_stop() {
    let mounted = mount(Response::Terminal).await;
    let sink = Arc::new(RecordingSink::default());
    let reply = mounted
        .models
        .resolve(&mounted.model)
        .unwrap()
        .complete(request(), context(Some(sink.clone())))
        .await
        .unwrap();
    assert_eq!(reply.usage, USAGE);
    let batches = sink.0.lock().unwrap();
    let events: Vec<_> = batches.iter().flatten().collect();
    assert_eq!(
        events
            .iter()
            .map(|event| event_type(event))
            .collect::<Vec<_>>(),
        [
            "message_start",
            "content_block_start",
            "content_block_delta",
            "assistant",
            "content_block_stop",
            "message_delta",
            "message_stop",
        ]
    );
    let LegacyModelEvent::Assistant { message, .. } = events[3] else {
        panic!("expected terminal assistant message");
    };
    assert_eq!(message["content"][0]["text"], "terminal text");
}

struct RejectCompletedBlock;

impl LegacyModelEventSink for RejectCompletedBlock {
    fn publish_batch(
        &self,
        events: Vec<LegacyModelEvent>,
    ) -> Pin<Box<dyn Future<Output = Result<(), ModelFailure>> + Send + '_>> {
        Box::pin(async move {
            if events
                .iter()
                .any(|event| event_type(event) == "content_block_stop")
            {
                return Err(ErrorCategory::Unavailable.into());
            }
            Ok(())
        })
    }
}

#[tokio::test]
async fn failing_block_publication_keeps_verified_terminal_usage() {
    let mounted = mount(Response::Text).await;
    let failure = mounted
        .models
        .resolve(&mounted.model)
        .unwrap()
        .complete(request(), context(Some(Arc::new(RejectCompletedBlock))))
        .await
        .unwrap_err();
    assert_eq!(failure.category, ErrorCategory::Unavailable);
    assert_eq!(failure.usage, Some(USAGE));
    assert_eq!(mounted.calls.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn successful_delta_only_stream_completes_blocks_without_replaying_text() {
    let mounted = mount(Response::DeltasOnly).await;
    let sink = Arc::new(RecordingSink::default());
    let reply = mounted
        .models
        .resolve(&mounted.model)
        .unwrap()
        .complete(request(), context(Some(sink.clone())))
        .await
        .unwrap();
    assert!(matches!(reply.action, ModelAction::Final(text) if text == "前中后"));
    assert_eq!(reply.usage, USAGE);

    let batches = sink.0.lock().unwrap();
    let events: Vec<_> = batches.iter().flatten().collect();
    let deltas: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            LegacyModelEvent::StreamEvent { event } if event["type"] == "content_block_delta" => {
                Some((&event["index"], &event["delta"]["text"]))
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        deltas,
        [
            (&json!(0), &json!("前")),
            (&json!(1), &json!("中")),
            (&json!(1), &json!("后"))
        ]
    );
    let assistant: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            LegacyModelEvent::Assistant { message, .. } => message["content"][0]["text"].as_str(),
            _ => None,
        })
        .collect();
    assert_eq!(assistant, ["前", "中后"]);
    assert_eq!(
        events
            .iter()
            .filter(|event| event_type(event) == "content_block_stop")
            .count(),
        2
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| event_type(event) == "message_stop")
            .count(),
        1
    );
    assert_eq!(event_type(events.last().unwrap()), "message_stop");
}
