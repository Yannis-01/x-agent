//! 新旧事件并行发布：同一次运行里，新事件（`agent-runtime/` 前缀、带统一外层）与旧事件
//! 同时发出。过渡期旧事件照常发布，对外 SSE 不变；新事件目前没有订阅方。

#[path = "support/loop_services.rs"]
mod loop_services;

use agent_runtime_contracts::execution_and_scheduling::{AgentOptions, Prompt, RunAgentRequest};
use agent_runtime_contracts::services::execution_and_scheduling::events as ev;
use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService;
use agent_runtime_events::SessionCompletedEvent;
use codeagent_plugin_agent_runtime::AgentRuntimePlugin;
use context_management_contracts::context::service::ContextService;
use cordis_plugin_sdk::{InjectSpec, Listener, ListenerOptions, Runtime, ServiceLease};
use futures_util::StreamExt;
use loop_services::{
    TestContext, TestModel, prepared, publish_context, publish_model, publish_sessions,
};
use model_access_contracts::inference::{Chunk, ContentBlock, LlmRuntimeApi};
use std::sync::{Arc, Mutex};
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
                Chunk::BlockStart(model_access_contracts::inference::BlockHeader {
                    attempt_id: 1,
                    message_id: Some("3f9c1a7b-2d4e-4c8e-9a1b-0c5d6e7f8a9b".into()),
                    model_request_id: None,
                    generation: None,
                    resolved_model_id: "model".into(),
                    resolved_model_name: None,
                    logical_model_id: None,
                    logical_model_name: None,
                }),
                Chunk::TextDelta {
                    block_index: 0,
                    text: "done".into(),
                },
                Chunk::BlockCompleted {
                    block_index: 0,
                    block: text.clone(),
                },
                loop_services::reply(vec![text], 1),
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
    old_completed: Arc<Mutex<usize>>,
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
                // 旧事件：同样的运行里照常发布。
                ctx.on(
                    Listener::<SessionCompletedEvent>::sync({
                        let old_completed = old_completed.clone();
                        move |_, _| {
                        *old_completed.lock().unwrap() += 1;
                        Ok(())
                        }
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
        .plugin(
            AgentRuntimePlugin,
            Some(Arc::new(ToolAuthority::new())),
        )
        .await
        .unwrap();
    let runtime = context.lease::<AgentRuntimeService>().unwrap();
    (host, runtime)
}

/// 新事件与旧事件在同一次运行里同时发布，新事件的外层字段符合约定。
#[tokio::test]
async fn new_events_are_published_next_to_old_events() {
    let seen = Seen::default();
    let old_completed = Arc::new(Mutex::new(0));
    let (host, runtime) =
        runtime_with_listeners(text_answer_model(), "s", seen.clone(), old_completed.clone()).await;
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
                "agent-runtime/loop.llm_block_received"
                    | "agent-runtime/loop.llm_chunk_received"
            )
        })
        .collect();
    assert_eq!(
        names,
        [
            "agent-runtime/agent.created",
            "agent-runtime/agent.started",
            "agent-runtime/loop.started",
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
    assert!(
        *old_completed.lock().unwrap() >= 1,
        "the old session.completed event must still be published"
    );
}