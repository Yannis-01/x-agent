//! 运行时事件：同一次运行里按顺序发出带统一外层的 `agent-runtime/` 事件，外层字段
//! 符合约定。

#[path = "support/mod.rs"]
mod support;
#[path = "support/tool_services.rs"]
mod tool_services;

use agent_runtime_contracts::execution_and_scheduling::{AgentOptions, Prompt, RunAgentRequest};
use agent_runtime_contracts::services::execution_and_scheduling::events as ev;
use agent_runtime_contracts::services::execution_and_scheduling::{
    AgentRuntimeService, LoopContinuationInput, LoopLifecycleHook, LoopPhaseHook, LoopStage,
    LoopStageNotification,
};
use codeagent_plugin_agent_runtime::AgentRuntimePlugin;
use context_management_contracts::context::service::ContextService;
use cordis_plugin_sdk::{Event as _, InjectSpec, Listener, ListenerOptions, Runtime, ServiceLease};
use futures_util::StreamExt;
use model_access_contracts::inference::{Chunk, ContentBlock, LlmRuntimeApi};
use std::sync::{Arc, Mutex};
use support::loop_services;
use support::loop_services::{
    TestContext, TestModel, prepared, publish_context, publish_model, publish_sessions,
};
use tokio::sync::Notify;
use tool_execution_contracts::ToolAuthority;

/// 监听器记录的事件类型名，按发布顺序排列。
type Seen = Arc<Mutex<Vec<String>>>;

/// 一次带正文内容的最终答复：响应开始、一个正文增量、块完成、成功终态。
/// 直接给出最终答复的模型流不经过响应开始标记，不会产生回复事件，所以这里带上它。
fn text_answer_model() -> impl LlmRuntimeApi {
    TestModel(|_| {
        let text = ContentBlock::Text {
            text: "done".into(),
            citations: None,
            cache_control: None,
        };
        Ok(prepared(move |_| {
            let chunks = vec![
                Chunk::Start(model_access_contracts::inference::BlockHeader {
                    attempt_id: 1,
                    message_id: Some("3f9c1a7b-2d4e-4c8e-9a1b-0c5d6e7f8a9b".into()),
                    model_request_id: None,
                    generation: None,
                    resolved_model_id: "model".into(),
                    resolved_model_name: None,
                    logical_model_id: None,
                    logical_model_name: None,
                }),
                Chunk::BlockStart {
                    block_index: 0,
                    r#type: model_access_contracts::inference::ContentBlockType::Text,
                },
                Chunk::TextDelta {
                    block_index: 0,
                    text: "done".into(),
                },
                Chunk::BlockCompleted {
                    block_index: 0,
                    block: text.clone(),
                },
                support::loop_services::reply(vec![text], 1),
            ];
            futures_util::stream::iter(chunks).boxed()
        }))
    })
}

/// 装配宿主：上下文、模型和会话服务的替身，加上真实的 agent-runtime 插件；
/// 监听器注册在另一个插件代次的上下文上，按全局范围订阅。
async fn runtime_with_listeners(
    model: impl LlmRuntimeApi + 'static,
    session_id: &str,
    seen: Seen,
) -> (Runtime, ServiceLease<AgentRuntimeService>) {
    let host = Runtime::new(tokio::runtime::Handle::current());
    let context_api = TestContext::default();
    publish_context(&host, context_api.clone()).await;
    publish_model(&host, model).await;
    let sessions = publish_sessions(&host).await;
    // 请求上下文按会话已写入的消息装配，与生产的上下文插件一致。
    context_api.attach_sessions(&sessions);

    let expected_session = session_id.to_owned();
    host.context()
        .inject(
            "test.new-events-listener",
            InjectSpec::none().require::<ContextService>(),
            move |ctx: cordis_plugin_sdk::PluginRunContext| {
                // 新事件：按类型订阅，核对外层后记录事件类型名。
                macro_rules! listen {
                    ($($event:ty),* $(,)?) => {$(
                        let sink = seen.clone();
                        let session_id = expected_session.clone();
                        ctx.on(
                            Listener::<$event>::sync(move |_, payload| {
                                assert_eq!(payload.source.as_deref(), Some("agent-runtime"));
                                assert_eq!(payload.version, "v1");
                                assert!(!payload.uuid.is_empty());
                                assert_eq!(
                                    payload.session_id.as_deref(),
                                    Some(session_id.as_str())
                                );
                                sink.lock().unwrap().push(payload.r#type.clone());
                                Ok(())
                            })
                            .options(ListenerOptions::global()),
                        )
                        .unwrap();
                    )*};
                }
                listen!(
                    ev::AgentCreatedEvent,
                    ev::AgentStartedEvent,
                    ev::LoopStartedEvent,
                    ev::ContextAssemblyStartedEvent,
                    ev::ContextAssemblyCompletedEvent,
                    ev::LlmReplyStartedEvent,
                    ev::LlmBlockReceivedEvent,
                    ev::LlmChunkReceivedEvent,
                    ev::LlmReplyCompletedEvent,
                    ev::AgentCompletedEvent,
                    ev::AgentStatusChangedEvent,
                );
                // Loop 开始事件的载荷是实例上下文：核对会话、提交标识，再按序记录类型名。
                let sink = seen.clone();
                let session_id = expected_session.clone();
                ctx.on(
                    Listener::<ev::AgentLoopStartEvent>::sync(move |_, payload| {
                        assert_eq!(
                            payload.properties.session_id.to_string(),
                            session_id,
                            "the loop start payload carries the session of this run"
                        );
                        assert!(
                            !payload.properties.submission_id.to_string().is_empty(),
                            "the loop start payload carries the submission of this run"
                        );
                        assert_eq!(
                            payload
                                .properties
                                .agent_context
                                .identity
                                .session_id
                                .to_string(),
                            session_id,
                        );
                        sink.lock().unwrap().push(payload.r#type.clone());
                        Ok(())
                    })
                    .options(ListenerOptions::global()),
                )
                .unwrap();
                async { Ok::<(), std::io::Error>(()) }
            },
        )
        .await
        .expect("listener context must activate");

    let context = host.context();
    context
        .plugin(AgentRuntimePlugin, Some(Arc::new(ToolAuthority::new())))
        .await
        .unwrap();
    let runtime = context.lease::<AgentRuntimeService>().unwrap();
    (host, runtime)
}

/// 同一次运行里运行时事件按顺序发布，外层字段符合约定。
#[tokio::test]
async fn runtime_events_are_published_in_order_with_the_envelope() {
    let seen = Seen::default();
    let (host, runtime) = runtime_with_listeners(text_answer_model(), "s", seen.clone()).await;
    let receipt = runtime
        .api
        .run_agent(RunAgentRequest::new(
            "s".into(),
            Prompt::text("hello"),
            AgentOptions::new("agent".into(), "assistant"),
        ))
        .await
        .unwrap();
    runtime
        .api
        .wait_submission(&"s".into(), &receipt.submission_id)
        .await
        .unwrap();
    drop(runtime);
    drop(host);

    let recorded = seen.lock().unwrap().clone();
    // 内容块和小块事件的数量由模型的分片决定，这里只要求至少有一条。
    let names: Vec<&str> = recorded
        .iter()
        .map(String::as_str)
        .filter(|name| {
            !matches!(
                *name,
                "agent-runtime/loop.llm_block_received" | "agent-runtime/loop.llm_chunk_received"
            )
        })
        .collect();
    assert_eq!(
        names,
        [
            "agent-runtime/agent.created",
            "agent-runtime/agent.started",
            "agent-runtime/loop.started",
            // 名称由契约定义，测试只按顺序核对，避免与契约版本耦合。
            ev::AgentLoopStartEvent::NAME,
            "agent-runtime/loop.context_assembly_started",
            "agent-runtime/loop.context_assembly_completed",
            "agent-runtime/loop.llm_reply_started",
            "agent-runtime/loop.llm_reply_completed",
            "agent-runtime/agent.completed",
            "agent-runtime/agent.status_changed",
        ]
    );
    assert!(
        recorded
            .iter()
            .any(|name| name == "agent-runtime/loop.llm_block_received"
                || name == "agent-runtime/loop.llm_chunk_received"),
        "the reply must publish at least one block or chunk event"
    );
}
/// 监听全部新事件，按发布顺序记录“事件类型名|细节”。细节只对少数事件有意义：
/// 工具调用事件记录调用标识，运行结束事件记录结果。
type Journal = Arc<Mutex<Vec<String>>>;

/// 在宿主上监听全部新事件。监听器注册在另一个插件代次的上下文里，按全局范围订阅。
async fn mount_journal(host: &Runtime, session_id: &str, journal: Journal) {
    let expected_session = session_id.to_owned();
    host.context()
        .inject(
            "test.new-events-journal",
            InjectSpec::none().require::<ContextService>(),
            move |ctx: cordis_plugin_sdk::PluginRunContext| {
                macro_rules! listen {
                    ($($event:ty => $detail:expr),* $(,)?) => {$(
                        let sink = journal.clone();
                        let session_id = expected_session.clone();
                        ctx.on(
                            Listener::<$event>::sync(move |_, payload| {
                                assert_eq!(payload.source.as_deref(), Some("agent-runtime"));
                                assert_eq!(payload.session_id.as_deref(), Some(session_id.as_str()));
                                let detail: String = $detail(&payload.properties);
                                sink.lock().unwrap().push(format!("{}|{}", payload.r#type, detail));
                                Ok(())
                            })
                            .options(ListenerOptions::global()),
                        )
                        .unwrap();
                    )*};
                }
                macro_rules! waterfall {
                    ($event:ty, $input:ty, $detail:expr) => {{
                        let sink = journal.clone();
                        ctx.on::<$event>(Listener::around(move |_, args: $input, next| {
                            let detail: String = $detail(&args);
                            sink.lock().unwrap().push(format!("{}|{}", <$event>::NAME, detail));
                            Box::pin(async move { next.run(args).await })
                        }).options(ListenerOptions::global())).unwrap();
                    }};
                }
                waterfall!(ev::LoopPromptWaterfall, ev::LoopPromptArgs, |_| String::new());
                waterfall!(ev::LoopLifecycleWaterfall, LoopLifecycleHook, |h: &LoopLifecycleHook| format!("{:?}", h.stage));
                waterfall!(ev::LoopPhaseWaterfall, LoopPhaseHook, |h: &LoopPhaseHook| format!("{:?}:{:?}", h.phase, h.result));
                waterfall!(ev::LoopLlmRequestPreWaterfall, ev::LoopLlmRequestPreArgs, |_| String::new());
                waterfall!(ev::MessageDisplayWaterfall, ev::MessageDisplayInput, |h: &ev::MessageDisplayInput| h.delta.clone());
                waterfall!(ev::LoopContinuationWaterfall, LoopContinuationInput, |_| String::new());
                listen!(
                    ev::AgentCreatedEvent => |_| String::new(),
                    ev::AgentStartedEvent => |_| String::new(),
                    ev::AgentAskedEvent => |_| String::new(),
                    ev::AgentRepliedEvent => |_| String::new(),
                    ev::AgentAbortingEvent => |_| String::new(),
                    ev::AgentCompletedEvent => |p: &ev::AgentCompleted| format!("{:?}", p.outcome),
                    ev::AgentDisposingEvent => |_| String::new(),
                    ev::AgentDisposedEvent => |_| String::new(),
                    ev::AgentStatusChangedEvent => |_| String::new(),
                    ev::LoopStartedEvent => |_| String::new(),
                    ev::LoopAbortingEvent => |_| String::new(),
                    ev::LoopStageEvent => |p: &LoopStageNotification| match &p.stage {
                        LoopStage::Before(phase) => format!("Before:{phase:?}"),
                        LoopStage::After { phase, result, .. } => format!("After:{phase:?}:{result:?}"),
                        LoopStage::Finalized { succeeded, .. } => format!("Finalized:{succeeded}"),
                        LoopStage::LoopEnd { outcome, .. } => format!("LoopEnd:{outcome:?}"),
                        stage => format!("{stage:?}"),
                    },
                    ev::ContextAssemblyStartedEvent => |_| String::new(),
                    ev::ContextAssemblyCompletedEvent => |_| String::new(),
                    ev::LlmReplyStartedEvent => |_| String::new(),
                    ev::LlmReplyCompletedEvent => |p: &ev::LlmReplyCompleted| match &p.outcome {
                        ev::LlmReplyOutcome::Completed => "Completed".into(),
                        ev::LlmReplyOutcome::Abandoned { .. } => "Abandoned".into(),
                        ev::LlmReplyOutcome::Failed { .. } => "Failed".into(),
                    },
                    ev::LlmBlockReceivedEvent => |_| String::new(),
                    ev::LlmChunkReceivedEvent => |_| String::new(),
                    ev::ToolCallStartedEvent => |p: &ev::ToolCallStarted| p.call_id.clone(),
                    ev::ToolCallCompletedEvent => |p: &ev::ToolCallCompleted| {
                        format!("{}:{:?}", p.call_id, p.result)
                    },
                );
                async { Ok::<(), std::io::Error>(()) }
            },
        )
        .await
        .expect("listener context must activate");
}

/// 装配宿主：上下文、模型、会话服务的替身，按需加上工具运行时的替身，然后加载真实的
/// agent-runtime 插件并监听全部新事件。返回的宿主必须在测试期间保持存活。
async fn runtime_with_journal(
    model: impl LlmRuntimeApi + 'static,
    journal: Journal,
    tools: Option<&tool_services::FakeToolRuntime>,
) -> (Runtime, ServiceLease<AgentRuntimeService>) {
    let host = Runtime::new(tokio::runtime::Handle::current());
    let context_api = TestContext::default();
    publish_context(&host, context_api.clone()).await;
    publish_model(&host, model).await;
    let sessions = publish_sessions(&host).await;
    context_api.attach_sessions(&sessions);
    if let Some(fake) = tools {
        tool_services::publish_tools(&host, fake).await;
    }
    mount_journal(&host, "s", journal).await;
    let context = host.context();
    context
        .plugin(AgentRuntimePlugin, Some(Arc::new(ToolAuthority::new())))
        .await
        .unwrap();
    let runtime = context.lease::<AgentRuntimeService>().unwrap();
    (host, runtime)
}

async fn submit(runtime: &ServiceLease<AgentRuntimeService>) {
    let receipt = runtime
        .api
        .run_agent(RunAgentRequest::new(
            "s".into(),
            Prompt::text("hello"),
            AgentOptions::new("agent".into(), "assistant"),
        ))
        .await
        .unwrap();
    let submission = receipt.submission_id.clone();
    runtime
        .api
        .wait_submission(&"s".into(), &submission)
        .await
        .unwrap();
}

/// 轮询直到条件成立；超过时限视为失败。
async fn wait_for(mut condition: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !condition() {
        assert!(
            std::time::Instant::now() < deadline,
            "condition not met in time"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

fn position(journal: &[String], prefix: &str) -> usize {
    journal
        .iter()
        .position(|entry| entry.starts_with(prefix))
        .unwrap_or_else(|| panic!("{prefix} must be published, got {journal:?}"))
}

/// 第 1 次请求返回一个名为 fast 的工具调用，之后直接给出最终答复。
/// 替身工具运行时只认这类普通名字；内置文本工具需要在权限域里另外登记。
fn one_tool_then_answer_model() -> impl LlmRuntimeApi {
    let first = Arc::new(std::sync::atomic::AtomicBool::new(true));
    TestModel(move |_| {
        let first = first.clone();
        Ok(prepared(move |_| {
            let chunks = if first.swap(false, std::sync::atomic::Ordering::SeqCst) {
                let call = ContentBlock::ToolUse {
                    id: "a".into(),
                    name: "fast".into(),
                    input: serde_json::json!({ "value": "a" }),
                    caller: None,
                    cache_control: None,
                };
                vec![
                    Chunk::BlockCompleted {
                        block_index: 0,
                        block: call.clone(),
                    },
                    loop_services::reply(vec![call], 1),
                ]
            } else {
                vec![loop_services::final_answer()]
            };
            futures_util::stream::iter(chunks).boxed()
        }))
    })
}

/// 每个工具调用各有一条开始和一条结束事件，带调用标识；结束事件在运行结束之前发布。
#[tokio::test]
async fn tool_call_events_are_published_per_call() {
    let journal = Journal::default();
    let tools = tool_services::FakeToolRuntime::new();
    let (host, runtime) =
        runtime_with_journal(one_tool_then_answer_model(), journal.clone(), Some(&tools)).await;
    let receipt = runtime
        .api
        .run_agent(RunAgentRequest::new(
            "s".into(),
            Prompt::text("hello"),
            AgentOptions::new("agent".into(), "assistant"),
        ))
        .await
        .unwrap();
    // 替身工具运行时扣住调用，直到测试放行：开始事件必须在放行之前就已经发布。
    wait_for(|| {
        journal
            .lock()
            .unwrap()
            .iter()
            .any(|entry| entry.starts_with("agent-runtime/loop.tool_call_started|a"))
    })
    .await;
    assert!(
        !journal
            .lock()
            .unwrap()
            .iter()
            .any(|entry| entry.starts_with("agent-runtime/loop.tool_call_completed|")),
        "the call is still running"
    );
    tools.release("a");
    runtime
        .api
        .wait_submission(&"s".into(), &receipt.submission_id)
        .await
        .unwrap();
    drop(runtime);
    drop(host);

    let recorded = journal.lock().unwrap().clone();
    let started = position(&recorded, "agent-runtime/loop.tool_call_started|a");
    let completed = position(&recorded, "agent-runtime/loop.tool_call_completed|a:");
    let finished = position(&recorded, "agent-runtime/agent.completed|");
    assert!(started < completed, "{recorded:?}");
    assert!(completed < finished, "{recorded:?}");
    assert_eq!(
        recorded
            .iter()
            .filter(|entry| entry.starts_with("agent-runtime/loop.tool_call_started|"))
            .count(),
        1
    );
    assert_eq!(
        recorded
            .iter()
            .filter(|entry| entry.starts_with("agent-runtime/loop.tool_call_completed|"))
            .count(),
        1
    );
}

/// 运行中被中止：先发布中止受理，再发布运行结束，最后发布对外状态变化。
#[tokio::test]
async fn abort_publishes_aborting_then_completed() {
    let started = Arc::new(Notify::new());
    let model = TestModel({
        let started = started.clone();
        move |_| {
            let started = started.clone();
            Ok(prepared(move |call| {
                let started = started.clone();
                futures_util::stream::once(async move {
                    started.notify_one();
                    call.signal.cancelled().await;
                    Chunk::Finish(Err(core_contracts::ErrorCategory::Cancelled.into()))
                })
                .boxed()
            }))
        }
    });
    let journal = Journal::default();
    let (host, runtime) = runtime_with_journal(model, journal.clone(), None).await;
    let receipt = runtime
        .api
        .run_agent(RunAgentRequest::new(
            "s".into(),
            Prompt::text("hello"),
            AgentOptions::new("agent".into(), "assistant"),
        ))
        .await
        .unwrap();
    started.notified().await;
    runtime.api.abort(&"s".into()).await.unwrap();
    runtime
        .api
        .wait_submission(&"s".into(), &receipt.submission_id)
        .await
        .unwrap();
    drop(runtime);
    drop(host);

    let recorded = journal.lock().unwrap().clone();
    let aborting = position(&recorded, "agent-runtime/agent.aborting|");
    let loop_aborting = position(&recorded, "agent-runtime/loop.aborting|");
    let finished = position(&recorded, "agent-runtime/agent.completed|Interrupted");
    let idle = position(&recorded, "agent-runtime/agent.status_changed|");
    assert!(
        aborting < loop_aborting && loop_aborting < finished && finished < idle,
        "{recorded:?}"
    );
}

/// 关闭实例：先发布进入关闭流程，worker 退出后发布已关闭。
#[tokio::test]
async fn dispose_publishes_disposing_then_disposed() {
    let journal = Journal::default();
    let (host, runtime) = runtime_with_journal(text_answer_model(), journal.clone(), None).await;
    let _ = submit(&runtime).await;
    runtime.api.dispose(&"s".into()).await.unwrap();
    drop(runtime);
    drop(host);

    let recorded = journal.lock().unwrap().clone();
    let disposing = position(&recorded, "agent-runtime/agent.disposing|");
    let disposed = position(&recorded, "agent-runtime/agent.disposed|");
    assert!(disposing < disposed, "{recorded:?}");
}

/// 模型流出错：回复结束事件带失败结果，运行结束事件的结果是失败。
#[tokio::test]
async fn failed_model_stream_publishes_a_failed_reply_completion() {
    let model = TestModel(|_| {
        Ok(prepared(move |_| {
            let chunks = vec![
                Chunk::Start(model_access_contracts::inference::BlockHeader {
                    attempt_id: 1,
                    message_id: Some("3f9c1a7b-2d4e-4c8e-9a1b-0c5d6e7f8a9b".into()),
                    model_request_id: None,
                    generation: None,
                    resolved_model_id: "model".into(),
                    resolved_model_name: None,
                    logical_model_id: None,
                    logical_model_name: None,
                }),
                Chunk::Finish(Err(core_contracts::ErrorCategory::Internal.into())),
            ];
            futures_util::stream::iter(chunks).boxed()
        }))
    });
    let journal = Journal::default();
    let (host, runtime) = runtime_with_journal(model, journal.clone(), None).await;
    let _ = submit(&runtime).await;
    drop(runtime);
    drop(host);

    let recorded = journal.lock().unwrap().clone();
    let endings: Vec<_> = recorded
        .iter()
        .map(String::as_str)
        .filter(|entry| {
            entry.starts_with("agent-runtime/loop.llm_reply_completed|")
                || entry.starts_with("agent-runtime/loop.stage|Finalized:")
                || entry.starts_with("agent-runtime/loop.stage|LoopEnd:")
                || entry.starts_with("agent-runtime/agent.completed|")
        })
        .collect();
    assert_eq!(
        endings,
        [
            "agent-runtime/loop.llm_reply_completed|Failed",
            "agent-runtime/loop.stage|Finalized:false",
            "agent-runtime/loop.stage|LoopEnd:Failed",
            "agent-runtime/agent.completed|Failed",
        ]
    );
}

#[tokio::test]
async fn text_reply_preserves_loop_event_and_hook_order() {
    let journal = Journal::default();
    let (_host, runtime) = runtime_with_journal(text_answer_model(), journal.clone(), None).await;
    submit(&runtime).await;
    let recorded = journal.lock().unwrap().clone();
    assert_eq!(
        recorded,
        [
            "agent-runtime/agent.created|",
            "agent-runtime/agent.started|",
            "agent-runtime/loop.started|",
            "agent-runtime/loop.prompt|",
            "agent-runtime/loop.lifecycle|BeforeLoopStart",
            "agent-runtime/loop.stage|LoopStart",
            "agent-runtime/loop.lifecycle|BeforeTurnStart",
            "agent-runtime/loop.stage|TurnStart",
            "agent-runtime/loop.phase|ContextAssembly:None",
            "agent-runtime/loop.stage|Before:ContextAssembly",
            "agent-runtime/loop.context_assembly_started|",
            "agent-runtime/loop.context_assembly_completed|",
            "agent-runtime/loop.phase|ContextAssembly:Some(Completed)",
            "agent-runtime/loop.stage|After:ContextAssembly:Completed",
            "agent-runtime/loop.phase|ModelRequest:None",
            "agent-runtime/loop.stage|Before:ModelRequest",
            "agent-runtime/loop.llm_request_pre_waterfall|",
            "agent-runtime/loop.llm_reply_started|",
            "agent-runtime/loop.llm_block_received|",
            "agent-runtime/message.display|done",
            "agent-runtime/loop.llm_chunk_received|",
            "agent-runtime/loop.llm_block_received|",
            "agent-runtime/loop.llm_reply_completed|Completed",
            "agent-runtime/loop.phase|ModelRequest:Some(Completed)",
            "agent-runtime/loop.stage|After:ModelRequest:Completed",
            "agent-runtime/loop.stage|After:ToolExecution:NotExecuted",
            "agent-runtime/loop.stage|TurnEnd",
            "agent-runtime/loop.lifecycle|AfterTurnEnd",
            "agent-runtime/loop.stage|Finalized:true",
            "agent-runtime/loop.continuation|",
            "agent-runtime/loop.lifecycle|BeforeLoopEnd",
            "agent-runtime/loop.stage|LoopEnd:Completed",
            "agent-runtime/agent.completed|Completed",
            "agent-runtime/agent.status_changed|",
        ]
    );
}
