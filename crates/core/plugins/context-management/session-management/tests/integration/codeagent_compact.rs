//! compact 提交路径：引擎产摘要后，用压缩边界和摘要替换消息区间。

use crate::support;

use context_management_contracts::session::MessageExt;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use codeagent_plugin_session_management::codeagent::context_token_meter::ContextTokenMeter;
use codeagent_plugin_session_management::plugin::codeagent::compact::CompactPlugin;
use context_management_contracts::BoxFuture;
use context_management_contracts::DecisionAction;
use context_management_contracts::QuerySource;
use context_management_contracts::context::context_token_meter::NormalizedTokenUsage;
use context_management_contracts::context::service::ContextService;
use context_management_contracts::context::service::ContextTokenMeterService;
use context_management_contracts::context::{
    ContextApi, ContextCommandArgs, ContextContext, ContextContextApi, ContextData, RequestContext,
    RequestContextOption, ViewError,
};
use context_management_contracts::session::{Message, MessageBlock, MessageId, MessageRevision};
use context_management_contracts::session_management::compact::{
    CompactDirection, CompactEngine, CompactError, CompactRequest, CompactResultOrigin,
    CompactTrigger, CompactionCommitted, CompactionDelta, CompactionEnded, CompactionResult,
    PostCompactDecision, PreCompactDecision,
};
use context_management_contracts::session_management::service::compact::{
    CompactPostCompactEvent, CompactPreCompactEvent, CompactService, CompactionDeltaEvent,
    CompactionEndedEvent,
};
use cordis_plugin_sdk::sdk::FunctionPlugin;
use cordis_plugin_sdk::{
    CallbackError, Listener, ListenerOptions, PluginRunContext, ResourceError,
};
use core_contracts::{CancellationToken, ModelRef, SessionId};

struct FakeContext;

impl ContextContextApi for FakeContext {
    fn get_request_context<'a>(
        &'a self,
        session_id: &'a SessionId,
        _revision: Option<MessageRevision>,
        model: ModelRef,
        query_source: QuerySource,
        _option: Option<RequestContextOption>,
    ) -> BoxFuture<'a, Result<RequestContext, ViewError>> {
        Box::pin(async move {
            Ok(RequestContext {
                session_id: session_id.clone(),
                revision: MessageRevision {
                    revision_id: "1".to_owned(),
                },
                model,
                query_source,
                system: Vec::new(),
                messages: Vec::new(),
                tools: Vec::new(),
            })
        })
    }

    fn get_usage<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _revision: Option<MessageRevision>,
    ) -> BoxFuture<'a, Result<Option<NormalizedTokenUsage>, ViewError>> {
        Box::pin(async { Ok(None) })
    }

    fn analyze_context<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _revision: Option<MessageRevision>,
        _model: ModelRef,
    ) -> BoxFuture<'a, Result<ContextData, ViewError>> {
        Box::pin(async { unimplemented!("not used by compaction") })
    }

    fn run_context_command<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _args: ContextCommandArgs,
        _model: ModelRef,
    ) -> BoxFuture<'a, Result<ContextData, ViewError>> {
        Box::pin(async { unimplemented!("not used by compaction") })
    }

    fn set_system_prompt<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _system_prompt: Option<String>,
    ) -> BoxFuture<'a, Result<(), ViewError>> {
        Box::pin(async { unimplemented!("not used by compaction") })
    }

    fn append_system_prompt<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _append_system_prompt: Option<String>,
    ) -> BoxFuture<'a, Result<(), ViewError>> {
        Box::pin(async { unimplemented!("not used by compaction") })
    }
}

impl ContextApi for FakeContext {
    fn create_session_context<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<ContextContext, ViewError>> {
        Box::pin(async { unimplemented!("not used by compaction") })
    }

    fn get_session_context<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<Option<ContextContext>, ViewError>> {
        Box::pin(async { unimplemented!("not used by compaction") })
    }

    fn delete_session_context<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<(), ViewError>> {
        Box::pin(async { unimplemented!("not used by compaction") })
    }
}

struct FakeEngine {
    seen_message_counts: Arc<Mutex<Vec<usize>>>,
}

impl CompactEngine for FakeEngine {
    fn compact<'a>(
        &'a self,
        _session_id: &'a SessionId,
        request: &'a RequestContext,
        _instructions: Option<String>,
        _direction: Option<CompactDirection>,
        _message_id: Option<context_management_contracts::session::MessageId>,
    ) -> BoxFuture<
        'a,
        Result<
            context_management_contracts::session_management::compact::CompactSummary,
            CompactError,
        >,
    > {
        let count = request.messages.len();
        Box::pin(async move {
            self.seen_message_counts.lock().unwrap().push(count);
            Ok(
                "<analysis>model draft</analysis>\n<summary>summary text</summary>"
                    .to_owned()
                    .into(),
            )
        })
    }
}

/// 返回固定摘要输出 token 的引擎：验证 CompactEngine 返回值里的 usage 直达压缩记账。
struct TokenEngine;

impl CompactEngine for TokenEngine {
    fn compact<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _request: &'a RequestContext,
        _instructions: Option<String>,
        _direction: Option<CompactDirection>,
        _message_id: Option<context_management_contracts::session::MessageId>,
    ) -> BoxFuture<
        'a,
        Result<
            context_management_contracts::session_management::compact::CompactSummary,
            CompactError,
        >,
    > {
        Box::pin(async {
            Ok(
                context_management_contracts::session_management::compact::CompactSummary {
                    text: "<summary>summary text</summary>".to_owned(),
                    output_tokens: 40,
                },
            )
        })
    }
}

async fn mount_context(root: &cordis_plugin_sdk::Context) {
    root.plugin(
        FunctionPlugin::new(
            "test.context",
            move |run: PluginRunContext, _: Arc<()>| async move {
                run.provide(Arc::new(ContextService {
                    api: Box::new(FakeContext),
                }))?;
                Ok::<_, ResourceError>(())
            },
        ),
        (),
    )
    .await
    .unwrap();
}

/// 挂真实计量服务（无本地词表，走采样加权粗估），供压缩记账使用。
async fn mount_real_meter(root: &cordis_plugin_sdk::Context) {
    root.plugin(
        FunctionPlugin::new(
            "test.real-meter",
            move |run: PluginRunContext, _: Arc<()>| async move {
                run.provide(Arc::new(ContextTokenMeterService {
                    api: Box::new(ContextTokenMeter::without_tokenizer()),
                }))?;
                Ok::<_, ResourceError>(())
            },
        ),
        (),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn post_compact_candidate_carries_token_counts_and_records_summary_anchor() {
    let (_runtime, root) = support::runtime();
    let session = Arc::new(support::FakeSession::new());
    let session_id = SessionId::from("session");
    session.register(&session_id);
    let mut assistant = support::message("m2", Message::Assistant, Vec::new());
    assistant.conversation_mut().unwrap().usage = Some(NormalizedTokenUsage {
        input_tokens: 1_000,
        output_tokens: 20,
        cache_creation_input_tokens: 0,
        cache_read_input_tokens: 0,
    });
    session.set_messages(vec![
        support::message(
            "m1",
            Message::User,
            vec![MessageBlock::Text {
                text: "x".repeat(400),
            }],
        ),
        assistant,
    ]);
    root.plugin(support::FakeSessionPlugin, session.clone())
        .await
        .unwrap();
    mount_context(&root).await;
    mount_real_meter(&root).await;
    root.plugin(codeagent_plugin_session_state::SessionStatePlugin, ())
        .await
        .unwrap();
    root.plugin(CompactPlugin, ()).await.unwrap();

    let service = root.get::<CompactService>().unwrap();
    service
        .call(|service, _| service.api.register_engine(Box::new(TokenEngine)))
        .unwrap()
        .unwrap();
    let seen_candidate = Arc::new(Mutex::new(None::<CompactionResult>));
    let candidate_slot = Arc::clone(&seen_candidate);
    root.plugin(
        FunctionPlugin::new(
            "test.collect-post-compact",
            move |run: PluginRunContext, _: Arc<()>| {
                let candidate_slot = Arc::clone(&candidate_slot);
                async move {
                    run.on(Listener::<CompactPostCompactEvent>::around(
                        move |_, payload, next| {
                            *candidate_slot.lock().unwrap() = Some(payload.candidate.clone());
                            Box::pin(async move { next.run(payload).await })
                        },
                    )
                    .options(ListenerOptions::global()))?;
                    Ok::<_, ResourceError>(())
                }
            },
        ),
        (),
    )
    .await
    .unwrap();

    let sid = session_id.clone();
    let committed = service
        .call_async(move |service, _| async move {
            service
                .api
                .request_compaction(&sid, compact_request())
                .await
        })
        .await
        .unwrap()
        .unwrap();
    let candidate = seen_candidate
        .lock()
        .unwrap()
        .clone()
        .expect("post/compact payload");
    assert_eq!(candidate.pre_compact_token_count, 1_000);
    // fallback 静态估算 900 + 引擎返回的摘要输出 token 40 = 940。
    assert_eq!(candidate.post_compact_token_count, 940);
    assert!(candidate.post_compact_token_count < candidate.pre_compact_token_count);
    assert_eq!(
        candidate.post_compact_token_count,
        candidate.true_post_compact_token_count
    );
    assert_eq!(committed.pre_tokens, candidate.pre_compact_token_count);

    let messages = session.messages_snapshot();
    let summary = messages
        .iter()
        .find(|message| message.head().id.0.starts_with("compact-summary-"))
        .expect("summary message");
    let anchor = summary
        .head()
        .meta
        .get("usageAnchor")
        .and_then(|value| value.get("input_tokens"))
        .and_then(serde_json::Value::as_u64);
    assert_eq!(anchor, Some(940));
    assert_eq!(anchor, Some(candidate.post_compact_token_count));
    assert_eq!(
        summary
            .head()
            .meta
            .get("usageAnchorOnly")
            .and_then(serde_json::Value::as_bool),
        Some(true)
    );
}

#[tokio::test]
async fn request_compaction_writes_boundary_and_summary() {
    let (_runtime, root) = support::runtime();
    let session = Arc::new(support::FakeSession::new());
    let session_id = SessionId::from("session");
    session.register(&session_id);
    session.set_messages(vec![
        support::message(
            "m1",
            Message::User,
            vec![MessageBlock::Text {
                text: "hello".to_owned(),
            }],
        ),
        support::message(
            "m2",
            Message::Assistant,
            vec![MessageBlock::Text {
                text: "hi".to_owned(),
            }],
        ),
    ]);
    root.plugin(support::FakeSessionPlugin, session.clone())
        .await
        .unwrap();
    mount_context(&root).await;
    root.plugin(codeagent_plugin_session_state::SessionStatePlugin, ()).await.unwrap();
    root.plugin(CompactPlugin, ()).await.unwrap();

    let service = root.get::<CompactService>().unwrap();
    let seen_message_counts = Arc::new(Mutex::new(Vec::new()));
    service
        .call(|service, _| {
            service.api.register_engine(Box::new(FakeEngine {
                seen_message_counts: Arc::clone(&seen_message_counts),
            }))
        })
        .unwrap()
        .unwrap();
    let request = CompactRequest {
        operation_id: "op".to_owned(),
        trigger: CompactTrigger::Manual,
        custom_instructions: None,
        message_id: None,
        direction: None,
        model: support::model_ref("model-a"),
        deadline: Instant::now() + Duration::from_secs(30),
        cancellation: CancellationToken::new(),
    };
    let committed = service
        .call_async(move |service, _| async move {
            service.api.request_compaction(&session_id, request).await
        })
        .await
        .unwrap()
        .unwrap();

    let messages = session.messages_snapshot();
    assert_eq!(messages.len(), 2);
    assert!(matches!(messages[0], Message::CompactBoundary(_)));
    assert!(messages[1].conversation().is_some());
    assert_eq!(messages[0].head().id.0, "compact-boundary-op");
    assert_eq!(messages[1].head().id.0, "compact-summary-op");
    assert_eq!(committed.operation_id, "op");
    let MessageBlock::Text { text } = &messages[1].blocks()[0] else {
        panic!("summary message must be text");
    };
    assert_eq!(text, "Compact summary\nsummary text");
    assert_eq!(
        committed.revision.revision_id,
        session.revision().to_string()
    );
}

/// 按给定方向提交一次压缩，返回引擎看到的待压缩消息数与提交后的会话消息。
async fn commit_with_direction(direction: CompactDirection) -> (usize, Vec<Message>) {
    let (_runtime, root) = support::runtime();
    let session = Arc::new(support::FakeSession::new());
    let session_id = SessionId::from("session");
    session.register(&session_id);
    session.set_messages(vec![
        support::message(
            "m1",
            Message::User,
            vec![MessageBlock::Text {
                text: "first".to_owned(),
            }],
        ),
        support::message(
            "m2",
            Message::User,
            vec![MessageBlock::Text {
                text: "pivot".to_owned(),
            }],
        ),
        support::message(
            "m3",
            Message::Assistant,
            vec![MessageBlock::Text {
                text: "last".to_owned(),
            }],
        ),
    ]);
    root.plugin(support::FakeSessionPlugin, session.clone())
        .await
        .unwrap();
    mount_context(&root).await;
    root.plugin(codeagent_plugin_session_state::SessionStatePlugin, ()).await.unwrap();
    root.plugin(CompactPlugin, ()).await.unwrap();

    let service = root.get::<CompactService>().unwrap();
    let seen_message_counts = Arc::new(Mutex::new(Vec::new()));
    service
        .call(|service, _| {
            service.api.register_engine(Box::new(FakeEngine {
                seen_message_counts: Arc::clone(&seen_message_counts),
            }))
        })
        .unwrap()
        .unwrap();
    service
        .call_async(move |service, _| async move {
            service
                .api
                .request_compaction(
                    &session_id,
                    CompactRequest {
                        operation_id: "op".to_owned(),
                        trigger: CompactTrigger::Manual,
                        custom_instructions: None,
                        message_id: Some(MessageId("m2".to_owned())),
                        direction: Some(direction),
                        model: support::model_ref("model-a"),
                        deadline: Instant::now() + Duration::from_secs(30),
                        cancellation: CancellationToken::new(),
                    },
                )
                .await
        })
        .await
        .unwrap()
        .unwrap();
    let count = seen_message_counts.lock().unwrap()[0];
    (count, session.messages_snapshot())
}

#[tokio::test]
async fn up_to_summarizes_only_messages_before_the_pivot() {
    let (count, messages) = commit_with_direction(CompactDirection::UpTo).await;
    assert_eq!(count, 1);
    assert_eq!(messages.len(), 4);
    assert!(matches!(messages[0], Message::CompactBoundary(_)));
    assert!(messages[1].conversation().is_some());
    assert!(messages[2].conversation().is_some());
    assert!(messages[3].conversation().is_some());
}

#[tokio::test]
async fn from_summarizes_only_messages_from_the_pivot() {
    let (count, messages) = commit_with_direction(CompactDirection::From).await;
    assert_eq!(count, 2);
    assert_eq!(messages.len(), 3);
    assert!(messages[0].conversation().is_some());
    assert!(matches!(messages[1], Message::CompactBoundary(_)));
    assert!(messages[2].conversation().is_some());
}

/// 挂一个 `pre/compact` 决策监听，返回固定的决策。
async fn mount_pre_decision(root: &cordis_plugin_sdk::Context, decision: PreCompactDecision) {
    let decision = Arc::new(decision);
    root.plugin(
        FunctionPlugin::new(
            "test.pre-compact",
            move |run: PluginRunContext, _: Arc<()>| {
                let decision = Arc::clone(&decision);
                async move {
                    run.on(
                        Listener::<CompactPreCompactEvent>::around(move |_, _args, _next| {
                            let decision = Arc::clone(&decision);
                            Box::pin(async move { Ok::<_, CallbackError>((*decision).clone()) })
                        })
                        .options(ListenerOptions::global()),
                    )?;
                    Ok::<_, ResourceError>(())
                }
            },
        ),
        (),
    )
    .await
    .unwrap();
}

/// 挂一个 `post/compact` 决策监听，返回固定的决策。
async fn mount_post_decision(root: &cordis_plugin_sdk::Context, decision: PostCompactDecision) {
    let decision = Arc::new(decision);
    root.plugin(
        FunctionPlugin::new(
            "test.post-compact",
            move |run: PluginRunContext, _: Arc<()>| {
                let decision = Arc::clone(&decision);
                async move {
                    run.on(
                        Listener::<CompactPostCompactEvent>::around(move |_, _args, _next| {
                            let decision = Arc::clone(&decision);
                            Box::pin(async move { Ok::<_, CallbackError>((*decision).clone()) })
                        })
                        .options(ListenerOptions::global()),
                    )?;
                    Ok::<_, ResourceError>(())
                }
            },
        ),
        (),
    )
    .await
    .unwrap();
}

fn provided_result(boundary: &str, summary: &str, text: &str) -> CompactionResult {
    CompactionResult {
        boundary_marker: support::compact_boundary(boundary),
        summary_messages: vec![support::message(
            summary,
            Message::System,
            vec![MessageBlock::Text {
                text: text.to_owned(),
            }],
        )],
        attachments: Vec::new(),
        hook_results: Vec::new(),
        replace_until: None,
        pre_compact_token_count: 0,
        post_compact_token_count: 0,
        true_post_compact_token_count: 0,
        summary_output_tokens: 0,
        trigger: CompactTrigger::Manual,
        messages_summarized: 2,
        direction: None,
        raw_summary: text.to_owned(),
        commit_ticket: None,
        origin: CompactResultOrigin::Engine,
    }
}

#[tokio::test]
async fn pre_compact_provided_result_skips_the_engine() {
    let (_runtime, root) = support::runtime();
    let session = Arc::new(support::FakeSession::new());
    let session_id = SessionId::from("session");
    session.register(&session_id);
    session.set_messages(vec![
        support::message(
            "m1",
            Message::User,
            vec![MessageBlock::Text {
                text: "hello".to_owned(),
            }],
        ),
        support::message(
            "m2",
            Message::Assistant,
            vec![MessageBlock::Text {
                text: "hi".to_owned(),
            }],
        ),
    ]);
    root.plugin(support::FakeSessionPlugin, session.clone())
        .await
        .unwrap();
    mount_context(&root).await;
    root.plugin(codeagent_plugin_session_state::SessionStatePlugin, ()).await.unwrap();
    root.plugin(CompactPlugin, ()).await.unwrap();

    let service = root.get::<CompactService>().unwrap();
    let seen_message_counts = Arc::new(Mutex::new(Vec::new()));
    service
        .call(|service, _| {
            service.api.register_engine(Box::new(FakeEngine {
                seen_message_counts: Arc::clone(&seen_message_counts),
            }))
        })
        .unwrap()
        .unwrap();
    mount_pre_decision(
        &root,
        PreCompactDecision {
            action: DecisionAction::Final,
            custom_instructions_override: None,
            provided_result: Some(provided_result(
                "provided-boundary",
                "provided-summary",
                "provided summary",
            )),
        },
    )
    .await;

    let sid = session_id.clone();
    let committed = service
        .call_async(move |service, _| async move {
            service
                .api
                .request_compaction(&sid, compact_request())
                .await
        })
        .await
        .unwrap()
        .unwrap();

    assert!(
        seen_message_counts.lock().unwrap().is_empty(),
        "pre/compact 直接给出结果时不应再调用压缩引擎"
    );
    assert_eq!(committed.summary_text, "provided summary");
    // 提供方入参没有操作标识字段：主流程以本次请求的操作标识重建边界与摘要消息，摘要正文取
    // 提供方给出的 `raw_summary`。
    let messages = session.messages_snapshot();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].head().id.0, "compact-boundary-op");
    assert_eq!(messages[1].head().id.0, "compact-summary-op");
    assert_eq!(committed.operation_id, "op");
    let MessageBlock::Text { text } = &messages[1].blocks()[0] else {
        panic!("summary message must be text");
    };
    assert_eq!(text, "Compact summary\nprovided summary");
}

/// 三条消息（`m1`、`m2`、`m3`）的会话挂上主流程与记录调用的引擎，`pre/compact` 直接给出替换终点
/// 为 `replace_until` 的结果；返回会话、引擎看到的调用与提交回执。
async fn commit_provided(
    replace_until: Option<&str>,
) -> (support::FakeSession, Vec<usize>, CompactionCommitted) {
    let (_runtime, root) = support::runtime();
    let session = support::FakeSession::new();
    let session_id = SessionId::from("session");
    session.register(&session_id);
    session.set_messages(
        ["m1", "m2", "m3"]
            .map(|id| support::user_message(id, id))
            .to_vec(),
    );
    root.plugin(support::FakeSessionPlugin, Arc::new(session.clone()))
        .await
        .unwrap();
    mount_context(&root).await;
    root.plugin(codeagent_plugin_session_state::SessionStatePlugin, ()).await.unwrap();
    root.plugin(CompactPlugin, ()).await.unwrap();
    let seen_message_counts = Arc::new(Mutex::new(Vec::new()));
    let engine = Arc::clone(&seen_message_counts);
    root.get::<CompactService>()
        .unwrap()
        .call(move |service, _| {
            service.api.register_engine(Box::new(FakeEngine {
                seen_message_counts: engine,
            }))
        })
        .unwrap()
        .unwrap();
    let mut result = provided_result("provided-boundary", "provided-summary", "provided summary");
    result.replace_until = replace_until.map(|id| MessageId(id.to_owned()));
    mount_pre_decision(
        &root,
        PreCompactDecision {
            action: DecisionAction::Final,
            custom_instructions_override: None,
            provided_result: Some(result),
        },
    )
    .await;

    let committed = root
        .get::<CompactService>()
        .unwrap()
        .call_async(move |service, _| async move {
            service
                .api
                .request_compaction(&session_id, compact_request())
                .await
        })
        .await
        .unwrap()
        .unwrap();
    let seen = seen_message_counts.lock().unwrap().clone();
    (session, seen, committed)
}

/// 直接给出的结果带替换终点时，只替换到它为止的消息，其后的消息原样保留。
#[tokio::test]
async fn pre_compact_provided_result_replaces_only_up_to_replace_until() {
    let (session, seen_message_counts, committed) = commit_provided(Some("m2")).await;

    assert!(
        seen_message_counts.is_empty(),
        "pre/compact 直接给出结果时不应再调用压缩引擎"
    );
    let messages = session.messages_snapshot();
    let ids: Vec<&str> = messages
        .iter()
        .map(|message| message.head().id.0.as_str())
        .collect();
    assert_eq!(ids, ["compact-boundary-op", "compact-summary-op", "m3"]);
    assert_eq!(committed.messages_summarized, 2);
}

/// 替换终点不在请求区间内时，不采用直接给出的结果，由压缩引擎生成摘要并替换整个区间。
#[tokio::test]
async fn pre_compact_provided_result_with_replace_until_outside_the_range_uses_the_engine() {
    let (session, seen_message_counts, committed) = commit_provided(Some("missing")).await;

    assert_eq!(
        seen_message_counts.len(),
        1,
        "替换终点不在请求区间内时应回退到压缩引擎"
    );
    assert_eq!(session.messages_snapshot().len(), 2);
    assert_eq!(committed.summary_text, "summary text");
    assert_eq!(committed.messages_summarized, 3);
}

#[tokio::test]
async fn pre_compact_abort_stops_before_the_engine() {
    let (_runtime, root) = support::runtime();
    let session = Arc::new(support::FakeSession::new());
    let session_id = SessionId::from("session");
    session.register(&session_id);
    session.set_messages(vec![
        support::message(
            "m1",
            Message::User,
            vec![MessageBlock::Text {
                text: "hello".to_owned(),
            }],
        ),
        support::message(
            "m2",
            Message::Assistant,
            vec![MessageBlock::Text {
                text: "hi".to_owned(),
            }],
        ),
    ]);
    root.plugin(support::FakeSessionPlugin, session.clone())
        .await
        .unwrap();
    mount_context(&root).await;
    root.plugin(codeagent_plugin_session_state::SessionStatePlugin, ()).await.unwrap();
    root.plugin(CompactPlugin, ()).await.unwrap();

    let service = root.get::<CompactService>().unwrap();
    let seen_message_counts = Arc::new(Mutex::new(Vec::new()));
    service
        .call(|service, _| {
            service.api.register_engine(Box::new(FakeEngine {
                seen_message_counts: Arc::clone(&seen_message_counts),
            }))
        })
        .unwrap()
        .unwrap();
    mount_pre_decision(
        &root,
        PreCompactDecision {
            action: DecisionAction::Abort,
            custom_instructions_override: None,
            provided_result: None,
        },
    )
    .await;

    let sid = session_id.clone();
    let failed = service
        .call_async(move |service, _| async move {
            service
                .api
                .request_compaction(&sid, compact_request())
                .await
        })
        .await
        .unwrap();

    assert!(failed.is_err(), "pre/compact Abort 应当中止本次压缩");
    assert!(seen_message_counts.lock().unwrap().is_empty());
    let messages = session.messages_snapshot();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].head().id.0, "m1");
}

#[tokio::test]
async fn post_compact_result_override_replaces_the_committed_result() {
    let (_runtime, root) = support::runtime();
    let session = Arc::new(support::FakeSession::new());
    let session_id = SessionId::from("session");
    session.register(&session_id);
    session.set_messages(vec![
        support::message(
            "m1",
            Message::User,
            vec![MessageBlock::Text {
                text: "hello".to_owned(),
            }],
        ),
        support::message(
            "m2",
            Message::Assistant,
            vec![MessageBlock::Text {
                text: "hi".to_owned(),
            }],
        ),
    ]);
    root.plugin(support::FakeSessionPlugin, session.clone())
        .await
        .unwrap();
    mount_context(&root).await;
    root.plugin(codeagent_plugin_session_state::SessionStatePlugin, ()).await.unwrap();
    root.plugin(CompactPlugin, ()).await.unwrap();

    let service = root.get::<CompactService>().unwrap();
    let seen_message_counts = Arc::new(Mutex::new(Vec::new()));
    service
        .call(|service, _| {
            service.api.register_engine(Box::new(FakeEngine {
                seen_message_counts: Arc::clone(&seen_message_counts),
            }))
        })
        .unwrap()
        .unwrap();
    mount_post_decision(
        &root,
        PostCompactDecision {
            action: DecisionAction::Final,
            result_override: Some(provided_result(
                "hook-boundary",
                "hook-summary",
                "hooked summary",
            )),
            autocontinue_enabled: true,
        },
    )
    .await;

    let sid = session_id.clone();
    let committed = service
        .call_async(move |service, _| async move {
            service
                .api
                .request_compaction(&sid, compact_request())
                .await
        })
        .await
        .unwrap()
        .unwrap();

    assert_eq!(
        seen_message_counts.lock().unwrap().len(),
        1,
        "post/compact 只是替换结果，引擎仍应跑一次"
    );
    assert_eq!(committed.summary_text, "hooked summary");
    let messages = session.messages_snapshot();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].head().id.0, "hook-boundary");
    assert_eq!(messages[1].head().id.0, "hook-summary");
}

#[tokio::test]
async fn post_compact_payload_carries_the_compaction_summary() {
    let (_runtime, root) = support::runtime();
    let session = Arc::new(support::FakeSession::new());
    let session_id = SessionId::from("session");
    session.register(&session_id);
    session.set_messages(vec![
        support::message(
            "m1",
            Message::User,
            vec![MessageBlock::Text {
                text: "hello".to_owned(),
            }],
        ),
        support::message(
            "m2",
            Message::Assistant,
            vec![MessageBlock::Text {
                text: "hi".to_owned(),
            }],
        ),
    ]);
    root.plugin(support::FakeSessionPlugin, session.clone())
        .await
        .unwrap();
    mount_context(&root).await;
    root.plugin(codeagent_plugin_session_state::SessionStatePlugin, ()).await.unwrap();
    root.plugin(CompactPlugin, ()).await.unwrap();

    let service = root.get::<CompactService>().unwrap();
    service
        .call(|service, _| {
            service.api.register_engine(Box::new(FakeEngine {
                seen_message_counts: Arc::new(Mutex::new(Vec::new())),
            }))
        })
        .unwrap()
        .unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    mount_post_payload_recorder(&root, Arc::clone(&seen)).await;

    let sid = session_id.clone();
    service
        .call_async(move |service, _| async move {
            service
                .api
                .request_compaction(&sid, compact_request())
                .await
        })
        .await
        .unwrap()
        .unwrap();

    let recorded = seen.lock().unwrap().clone();
    assert_eq!(
        recorded,
        [(
            "<analysis>model draft</analysis>\n<summary>summary text</summary>".to_owned(),
            "Compact summary\nsummary text".to_owned(),
        )],
        "post/compact 的载荷同时给出模型返回的纯摘要与写入转录的摘要正文"
    );
}

/// 挂一个 `post/compact` 监听，把载荷里的摘要字段记录下来。
async fn mount_post_payload_recorder(
    root: &cordis_plugin_sdk::Context,
    seen: Arc<Mutex<Vec<(String, String)>>>,
) {
    root.plugin(
        FunctionPlugin::new(
            "test.post-compact-payload",
            move |run: PluginRunContext, _: Arc<()>| {
                let seen = Arc::clone(&seen);
                async move {
                    run.on(
                        Listener::<CompactPostCompactEvent>::around(move |_, args, next| {
                            let seen = Arc::clone(&seen);
                            Box::pin(async move {
                                seen.lock()
                                    .unwrap()
                                    .push((args.summary.clone(), args.summary_text.clone()));
                                next.run(args).await
                            })
                        })
                        .options(ListenerOptions::global()),
                    )?;
                    Ok::<_, ResourceError>(())
                }
            },
        ),
        (),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn post_compact_replaced_summary_drives_the_receipt_events_and_persisted_message() {
    let (_runtime, root) = support::runtime();
    let session = Arc::new(support::FakeSession::new());
    let session_id = SessionId::from("session");
    session.register(&session_id);
    session.set_messages(vec![
        support::message(
            "m1",
            Message::User,
            vec![MessageBlock::Text {
                text: "hello".to_owned(),
            }],
        ),
        support::message(
            "m2",
            Message::Assistant,
            vec![MessageBlock::Text {
                text: "hi".to_owned(),
            }],
        ),
    ]);
    root.plugin(support::FakeSessionPlugin, session.clone())
        .await
        .unwrap();
    mount_context(&root).await;
    root.plugin(codeagent_plugin_session_state::SessionStatePlugin, ()).await.unwrap();
    root.plugin(CompactPlugin, ()).await.unwrap();

    let service = root.get::<CompactService>().unwrap();
    service
        .call(|service, _| {
            service.api.register_engine(Box::new(FakeEngine {
                seen_message_counts: Arc::new(Mutex::new(Vec::new())),
            }))
        })
        .unwrap()
        .unwrap();

    // 替换结果的摘要消息正文与它自带的 `raw_summary` 不一致：消息、回执与事件都必须以
    // 实际写入会话的摘要消息为准。
    let mut replaced = provided_result("hook-boundary", "hook-summary", "hooked summary");
    replaced.raw_summary = "engine summary".to_owned();
    mount_post_decision(
        &root,
        PostCompactDecision {
            action: DecisionAction::Final,
            result_override: Some(replaced),
            autocontinue_enabled: true,
        },
    )
    .await;
    let deltas = Arc::new(Mutex::new(Vec::new()));
    let ended = Arc::new(Mutex::new(Vec::new()));
    mount_compaction_event_recorder(&root, Arc::clone(&deltas), Arc::clone(&ended)).await;

    let sid = session_id.clone();
    let committed = service
        .call_async(move |service, _| async move {
            service
                .api
                .request_compaction(&sid, compact_request())
                .await
        })
        .await
        .unwrap()
        .unwrap();

    assert_eq!(committed.summary_text, "hooked summary");
    let messages = session.messages_snapshot();
    assert_eq!(messages[0].head().id.0, "hook-boundary");
    assert_eq!(messages[1].head().id.0, "hook-summary");
    let persisted =
        messages[1]
            .conversation()
            .unwrap()
            .content
            .iter()
            .find_map(|block| match block {
                MessageBlock::Text { text } => Some(text.as_str()),
                _ => None,
            });
    assert_eq!(
        persisted,
        Some("hooked summary"),
        "落盘的摘要消息来自替换后的结果"
    );
    assert_eq!(
        deltas
            .lock()
            .unwrap()
            .iter()
            .map(|delta| delta.text.clone())
            .collect::<Vec<_>>(),
        ["hooked summary"],
        "compaction/delta 发送替换后的摘要正文"
    );
    assert_eq!(
        ended
            .lock()
            .unwrap()
            .iter()
            .filter_map(|event| event.summary_text.clone())
            .collect::<Vec<_>>(),
        ["hooked summary"],
        "compaction/ended 发送替换后的摘要正文"
    );
}

/// 挂 `compaction/delta` 与 `compaction/ended` 的观察者，记录发布出来的载荷。
async fn mount_compaction_event_recorder(
    root: &cordis_plugin_sdk::Context,
    deltas: Arc<Mutex<Vec<CompactionDelta>>>,
    ended: Arc<Mutex<Vec<CompactionEnded>>>,
) {
    root.plugin(
        FunctionPlugin::new(
            "test.compaction.delta",
            move |run: PluginRunContext, _: Arc<()>| {
                let deltas = Arc::clone(&deltas);
                async move {
                    run.on(Listener::<CompactionDeltaEvent>::observer(move |_, args| {
                        deltas.lock().unwrap().push(args.properties);
                        async { Ok(()) }
                    })
                    .options(ListenerOptions::global()))?;
                    Ok::<_, ResourceError>(())
                }
            },
        ),
        (),
    )
    .await
    .unwrap();
    root.plugin(
        FunctionPlugin::new(
            "test.compaction.ended",
            move |run: PluginRunContext, _: Arc<()>| {
                let ended = Arc::clone(&ended);
                async move {
                    run.on(Listener::<CompactionEndedEvent>::observer(move |_, args| {
                        ended.lock().unwrap().push(args.properties);
                        async { Ok(()) }
                    })
                    .options(ListenerOptions::global()))?;
                    Ok::<_, ResourceError>(())
                }
            },
        ),
        (),
    )
    .await
    .unwrap();
}

fn compact_request() -> CompactRequest {
    CompactRequest {
        operation_id: "op".to_owned(),
        trigger: CompactTrigger::Manual,
        custom_instructions: None,
        message_id: None,
        direction: None,
        model: support::model_ref("model-a"),
        deadline: Instant::now() + Duration::from_secs(30),
        cancellation: CancellationToken::new(),
    }
}

#[path = "codeagent_compact/cancellation.rs"]
mod cancellation;
#[path = "codeagent_compact/post_failure.rs"]
mod post_failure;
