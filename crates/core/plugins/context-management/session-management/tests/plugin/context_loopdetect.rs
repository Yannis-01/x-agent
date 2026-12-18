//! `context-loopdetect` 的 Cordis 接线测试：订阅模型请求的 `model-chunk/received` hook 做复读
//! 检测、命中后以 hook 错误结束请求，并由轮次生命周期驱动纠偏注入与自愈。
//!
//! 走真实运行时：挂载插件（`prepare` → `apply`）后从根上下文派发 `LoopLifecycleWaterfall`
//! 与 `ModelChunkEvent`，再从发布的服务读取检测状态、从会话服务读取注入的反馈消息。

use super::support;
use agent_runtime_contracts::execution_and_scheduling::{
    AgentContext, AgentId, Continuation, ErrorPhase, LoopError, LoopErrorReason, LoopPayload,
    RunId, TurnSummary,
};
use agent_runtime_contracts::services::execution_and_scheduling::events::{
    LoopContinuationWaterfall, LoopLifecycleWaterfall,
};
use agent_runtime_contracts::services::execution_and_scheduling::{
    LoopContinuationInput, LoopLifecycleHook, LoopLifecycleStage,
};
use cac_llm_contracts::{ModelChunkArgs, ModelChunkEvent, ModelChunkOutput, ModelChunkView};
use codeagent_plugin_session_management::ContextServiceSnapshot;
use codeagent_plugin_session_management::codeagent::event_envelope::envelope_for;
use codeagent_plugin_session_management::plugin::codeagent::context_loopdetect::ContextLoopdetectPlugin;
use context_management_contracts::SessionId;
use context_management_contracts::ToolCallId;
use context_management_contracts::context::service::ContextLoopdetectService;
use context_management_contracts::session::service::SessionClosedEvent;
use context_management_contracts::session::{
    ConversationMessageExt, CreateSessionParams, Message, MessageBlock, SessionApi,
    SessionClosedPayload,
};
use cordis_plugin_sdk::{Event, PreparedPlugin};
use core_contracts::CancellationToken;
use model_access_contracts::inference::ContentBlock;
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;
use tokio::runtime::Handle;

/// 测试用的 Agent 标识：模型 hook 载荷按它归因到会话。
const AGENT: &str = "agent-loopdetect";

/// 等待条件成立；事件分发可能是异步的，用轮询代替固定 sleep。
async fn wait_until(mut condition: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !condition() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("condition becomes true before timeout");
}

/// 一个轮次生命周期事件；Agent 上下文带本次请求的实例标识。
fn lifecycle(session: &SessionId, stage: LoopLifecycleStage) -> LoopLifecycleHook {
    LoopLifecycleHook {
        session_id: session.clone(),
        run_id: RunId::new("run-loopdetect"),
        turn_id: Some("turn-loopdetect".into()),
        stage,
        payload: LoopPayload {
            agent_context: Arc::new(AgentContext {
                agent_id: AgentId::new(AGENT),
                ..Default::default()
            }),
            ..Default::default()
        },
        run_usage: Default::default(),
        turn_usage: None,
    }
}

/// 派发一次轮次生命周期事件。
async fn dispatch_lifecycle(root: &cordis_plugin_sdk::Context, hook: LoopLifecycleHook) {
    root.waterfall::<LoopLifecycleWaterfall, _, _>(hook, |_| async {
        Ok::<_, cordis_plugin_sdk::CallbackError>(LoopPayload::default())
    })
    .await
    .expect("生命周期事件分发必须成功");
}

/// 一个文本分片：`agent_id` 由调用方给出，`attempt` 固定为 1。
fn text_chunk(text: &str) -> ModelChunkArgs {
    ModelChunkArgs {
        model: support::model_ref("model-x"),
        attempt: 1_u32,
        agent_id: Some(AGENT.to_owned()),
        session_id: None,
        chunk: ModelChunkView::TextDelta {
            block_index: 0_u32,
            text: text.to_owned(),
        },
        cancellation: CancellationToken::new(),
    }
}

/// 一个工具调用完成块。
fn tool_chunk(index: usize) -> ModelChunkArgs {
    ModelChunkArgs {
        model: support::model_ref("model-x"),
        attempt: 1_u32,
        agent_id: Some(AGENT.to_owned()),
        session_id: None,
        chunk: ModelChunkView::BlockCompleted {
            block_index: 1_u32,
            block: ContentBlock::ToolUse {
                id: format!("call-{index}"),
                name: "Read".to_owned(),
                input: json!({"path": "notes.txt"}),
                caller: None,
                cache_control: None,
            },
        },
        cancellation: CancellationToken::new(),
    }
}

/// 派发一次模型分片 hook，返回订阅方的决策输出。
async fn dispatch_chunk(
    root: &cordis_plugin_sdk::Context,
    args: ModelChunkArgs,
) -> ModelChunkOutput {
    root.waterfall::<ModelChunkEvent, _, _>(args, |_| async {
        Ok::<_, cordis_plugin_sdk::CallbackError>(ModelChunkOutput::default())
    })
    .await
    .expect("模型分片事件分发必须成功")
}

/// 重复的循环文本：每句相同，满足内容复读的候选条件。
fn repeated_sentence(times: usize) -> String {
    (0_usize..times)
        .map(|_| "The quick brown fox jumps over the lazy dog.")
        .collect()
}

/// 用真实运行时装配插件与会话替身，返回上下文、服务与假会话。
async fn harness() -> (
    cordis_plugin_sdk::Runtime,
    cordis_plugin_sdk::Context,
    Arc<support::FakeSession>,
    Arc<ContextLoopdetectService>,
) {
    let runtime = cordis_plugin_sdk::Runtime::new(Handle::current());
    let root = runtime.context();
    let session = Arc::new(support::FakeSession::new());
    root.plugin(support::FakeSessionPlugin, session.clone())
        .await
        .unwrap();
    root.spawn(PreparedPlugin::prepare(ContextLoopdetectPlugin, ()).unwrap())
        .await
        .unwrap();
    let service = root
        .service_snapshot::<ContextLoopdetectService>()
        .expect("插件必须发布复读检测服务");
    (runtime, root, session, service)
}

/// 命中后：hook 输出带错误、纠偏反馈在下一轮注入、轮末消费中止登记并自愈。
#[tokio::test]
async fn detection_aborts_with_error_and_injects_feedback() {
    let (_runtime, root, fake_session, service) = harness().await;
    let session = SessionId::from("session-loopdetect-abort");
    fake_session
        .create_session(CreateSessionParams {
            session_id: Some(session.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    // 轮次开始：登记 Agent → 会话的归属。
    dispatch_lifecycle(
        &root,
        lifecycle(&session, LoopLifecycleStage::BeforeTurnStart),
    )
    .await;

    // 命中 → hook 输出带自定义错误，宿主据此结束本次模型请求。
    let text = repeated_sentence(100_usize);
    let mut aborted = false;
    for piece in text.chars().collect::<Vec<char>>().chunks(500_usize) {
        let piece: String = piece.iter().collect();
        let output = dispatch_chunk(&root, text_chunk(&piece)).await;
        if output.error.is_some() {
            aborted = true;
            break;
        }
    }
    assert!(aborted, "命中后必须以 hook 错误结束本次模型请求");
    let error = dispatch_chunk(&root, text_chunk("again")).await;
    assert!(
        error.error.is_none(),
        "同一轮已中止过：后续分片不再重复报错"
    );
    // 中止后命中缓存被清掉（否则下一次模型响应的第一个分片会再次命中），但重试计数保留。
    assert_eq!(
        service.api.session_state(&session).content_retry_count,
        1_u32
    );

    // 重试轮的轮次开始：暂存的纠偏反馈写成 `<system-reminder>` 用户消息。
    dispatch_lifecycle(
        &root,
        lifecycle(&session, LoopLifecycleStage::BeforeTurnStart),
    )
    .await;
    let view = fake_session.get_session_messages(&session, None).unwrap();
    let feedback = view.messages.iter().find_map(|message| match message {
        Message::User(body) => body.content.iter().find_map(|block| match block {
            MessageBlock::Text { text } => {
                text.starts_with("<system-reminder>").then(|| text.clone())
            }
            _ => None,
        }),
        _ => None,
    });
    assert!(
        feedback
            .unwrap_or_default()
            .contains("Repetition detected in your previous output."),
        "会话里必须有 L1 纠偏反馈"
    );

    // 轮末消费中止登记：中止轮记一次复读，不清零；干净轮再清零（自愈）。
    dispatch_lifecycle(&root, lifecycle(&session, LoopLifecycleStage::AfterTurnEnd)).await;
    assert_eq!(
        service.api.session_state(&session).content_retry_count,
        1_u32
    );
    dispatch_lifecycle(&root, lifecycle(&session, LoopLifecycleStage::AfterTurnEnd)).await;
    assert_eq!(
        service.api.session_state(&session).content_retry_count,
        0_u32
    );
}

/// 工具调用块进入工具复读检测；未登记 Agent 或会话关闭后不再命中。
#[tokio::test]
async fn tool_blocks_drive_detection_and_close_releases_state() {
    let (_runtime, root, _fake_session, service) = harness().await;
    let session = SessionId::from("session-loopdetect-tool");
    dispatch_lifecycle(
        &root,
        lifecycle(&session, LoopLifecycleStage::BeforeTurnStart),
    )
    .await;

    let mut aborted = false;
    for index in 0_usize..20_usize {
        let output = dispatch_chunk(&root, tool_chunk(index)).await;
        if output.error.is_some() {
            aborted = true;
            break;
        }
    }
    wait_until(|| service.api.session_state(&session).tool_detected).await;
    assert!(aborted, "工具复读命中后必须以 hook 错误结束本轮");
    assert_eq!(service.api.session_state(&session).tool_retry_count, 1_u32);

    // 会话关闭：检测状态与 Agent 归属一起释放。
    root.emit::<SessionClosedEvent>(envelope_for::<SessionClosedEvent, _>(
        &session.clone(),
        SessionClosedPayload {
            cwd: None,
            reason: context_management_contracts::session::SessionCloseReason::Other,
            parent_session_id: None,
            parent_type: None,
        },
    ))
    .expect("session closed emit must succeed");
    wait_until(|| {
        service.api.session_state(&session)
            == context_management_contracts::context::context_loopdetect::SessionLoopState::default(
            )
    })
    .await;
}

/// 未登记 Agent 的分片不做检测，也不影响其它会话。
#[tokio::test]
async fn unknown_agent_is_ignored() {
    let (_runtime, root, _fake_session, service) = harness().await;
    let session = SessionId::from("session-loopdetect-unknown");
    let mut args = text_chunk(&repeated_sentence(100_usize));
    args.agent_id = None;
    let output = dispatch_chunk(&root, args).await;
    assert!(output.error.is_none());
    assert_eq!(
        service.api.session_state(&session),
        context_management_contracts::context::context_loopdetect::SessionLoopState::default()
    );
}

/// 一个续推询问的入参：本轮以一个模型请求失败结算。
fn continuation_input(
    session: &SessionId,
    message: &str,
    reason: LoopErrorReason,
) -> LoopContinuationInput {
    LoopContinuationInput {
        session_id: session.clone(),
        run_id: RunId::new("run-loopdetect"),
        turn: TurnSummary::default(),
        turn_count: 1_usize,
        tool_call_count: 0_usize,
        error: Some(LoopError {
            turn_id: None,
            phase: ErrorPhase::ModelRequest,
            reason,
            message: message.to_owned(),
            retryable: false,
        }),
    }
}

/// 派发一次续推询问，返回监听器给出的决定。
async fn dispatch_continuation(
    root: &cordis_plugin_sdk::Context,
    input: LoopContinuationInput,
) -> Continuation {
    root.waterfall::<LoopContinuationWaterfall, _, _>(input, |_| async {
        Ok::<_, cordis_plugin_sdk::CallbackError>(Continuation::default())
    })
    .await
    .expect("续推询问分发必须成功")
}

/// 命中复读中止后，续推询问要求宿主重试本轮；重试轮开始会清除许可。
#[tokio::test]
async fn loop_abort_requests_a_turn_retry() {
    let (_runtime, root, fake_session, service) = harness().await;
    let session = SessionId::from("session-loopdetect-retry");
    fake_session
        .create_session(CreateSessionParams {
            session_id: Some(session.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    dispatch_lifecycle(
        &root,
        lifecycle(&session, LoopLifecycleStage::BeforeTurnStart),
    )
    .await;

    let text = repeated_sentence(100_usize);
    let mut aborted = false;
    for piece in text.chars().collect::<Vec<char>>().chunks(500_usize) {
        let piece: String = piece.iter().collect();
        if dispatch_chunk(&root, text_chunk(&piece))
            .await
            .error
            .is_some()
        {
            aborted = true;
            break;
        }
    }
    assert!(aborted);
    // 轮末结算后重试许可仍在：续推询问据此要求重试。
    dispatch_lifecycle(&root, lifecycle(&session, LoopLifecycleStage::AfterTurnEnd)).await;
    assert!(service.api.should_retry(&session));
    let decision = dispatch_continuation(
        &root,
        continuation_input(&session, "invalid_request", LoopErrorReason::HandlerFailed),
    )
    .await;
    assert!(decision.is_continue, "复读中止后必须要求宿主重试一轮");
    assert_eq!(decision.source, "context-loopdetect");

    // 重试轮开始：清除许可，反馈已经注入。
    dispatch_lifecycle(
        &root,
        lifecycle(&session, LoopLifecycleStage::BeforeTurnStart),
    )
    .await;
    assert!(!service.api.should_retry(&session));
    let view = fake_session.get_session_messages(&session, None).unwrap();
    assert!(
        view.messages
            .iter()
            .any(|message| matches!(message, Message::User(body)
        if body.content.iter().any(|block| matches!(block, MessageBlock::Text { text }
            if text.starts_with("<system-reminder>")))))
    );
}

/// idle 超时与复读同时命中：按 idle 处理，不再要求重试并终止恢复。
#[tokio::test]
async fn idle_timeout_conflict_terminates_recovery() {
    let (_runtime, root, fake_session, service) = harness().await;
    let session = SessionId::from("session-loopdetect-idle");
    fake_session
        .create_session(CreateSessionParams {
            session_id: Some(session.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    dispatch_lifecycle(
        &root,
        lifecycle(&session, LoopLifecycleStage::BeforeTurnStart),
    )
    .await;
    let text = repeated_sentence(100_usize);
    for piece in text.chars().collect::<Vec<char>>().chunks(500_usize) {
        let piece: String = piece.iter().collect();
        if dispatch_chunk(&root, text_chunk(&piece))
            .await
            .error
            .is_some()
        {
            break;
        }
    }
    dispatch_lifecycle(&root, lifecycle(&session, LoopLifecycleStage::AfterTurnEnd)).await;
    let decision = dispatch_continuation(
        &root,
        continuation_input(&session, "idle timeout reached", LoopErrorReason::Transient),
    )
    .await;
    assert!(!decision.is_continue, "idle 冲突时不能要求重试");
    assert!(!service.api.should_retry(&session));
    assert!(service.api.session_state(&session).skip_detection);
}

/// 中止轮已经写入的 tool_use 在重试轮开始前补齐合成 tool_result。
#[tokio::test]
async fn retry_turn_backfills_skipped_tool_results() {
    let (_runtime, root, fake_session, service) = harness().await;
    let session = SessionId::from("session-loopdetect-toolfill");
    fake_session
        .create_session(CreateSessionParams {
            session_id: Some(session.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    // 之前一轮已经写入带 tool_use 的助手消息，但本轮被中止、没有执行工具。
    fake_session
        .append_message(
            &session,
            Message::Assistant(ConversationMessageExt::new(vec![MessageBlock::ToolUse {
                id: ToolCallId::new("call-9".to_owned()),
                name: "Read".to_owned(),
                input: json!({"path": "notes.txt"}),
            }])),
            None,
        )
        .await
        .unwrap();
    dispatch_lifecycle(
        &root,
        lifecycle(&session, LoopLifecycleStage::BeforeTurnStart),
    )
    .await;

    let text = repeated_sentence(100_usize);
    for piece in text.chars().collect::<Vec<char>>().chunks(500_usize) {
        let piece: String = piece.iter().collect();
        if dispatch_chunk(&root, text_chunk(&piece))
            .await
            .error
            .is_some()
        {
            break;
        }
    }
    assert!(service.api.should_retry(&session));
    dispatch_lifecycle(&root, lifecycle(&session, LoopLifecycleStage::AfterTurnEnd)).await;
    dispatch_lifecycle(
        &root,
        lifecycle(&session, LoopLifecycleStage::BeforeTurnStart),
    )
    .await;

    let view = fake_session.get_session_messages(&session, None).unwrap();
    let backfilled = view.messages.iter().any(|message| match message {
        Message::Tool(body) => body.content.iter().any(|block| match block {
            MessageBlock::ToolResult {
                tool_use_id,
                content,
                ..
            } => {
                tool_use_id == &ToolCallId::new("call-9".to_owned())
                    && content
                        .as_str()
                        .is_some_and(|text| text.contains("tool execution skipped"))
            }
            _ => false,
        }),
        _ => false,
    });
    assert!(backfilled, "重试轮必须为未执行的工具调用补合成结果");
}

// ------------------------------ 黑盒场景套件 ------------------------------
//
// 覆盖：两类复读（内容 text / thinking、工具调用）、命中后中止与续推重试、L1→L2 升级、
// 复读后恢复（重试轮干净结束）、复读后自愈（内容一轮清零 / 工具连续 15 轮清零）、
// compact 源只终止不重试、`loop.detected` 领域事件发布、以及新输入清理中间态。

/// 指定尝试序号的文本分片：重试轮用新的尝试序号，内容检测据此重置本回复的流式历史。
fn text_chunk_at(attempt: u32, text: &str) -> ModelChunkArgs {
    ModelChunkArgs {
        model: support::model_ref("model-x"),
        attempt,
        agent_id: Some(AGENT.to_owned()),
        session_id: None,
        chunk: ModelChunkView::TextDelta {
            block_index: 0_u32,
            text: text.to_owned(),
        },
        cancellation: CancellationToken::new(),
    }
}

/// 指定尝试序号的推理分片。
fn thinking_chunk_at(attempt: u32, text: &str) -> ModelChunkArgs {
    ModelChunkArgs {
        model: support::model_ref("model-x"),
        attempt,
        agent_id: Some(AGENT.to_owned()),
        session_id: None,
        chunk: ModelChunkView::ReasoningDelta {
            block_index: 0_u32,
            delta: model_access_contracts::inference::ReasoningDelta::Thinking {
                text: text.to_owned(),
                signature: None,
            },
        },
        cancellation: CancellationToken::new(),
    }
}

/// 分批喂入循环文本，返回是否在某一片命中并以错误结束。
async fn feed_text_until_abort(
    root: &cordis_plugin_sdk::Context,
    attempt: u32,
    text: &str,
) -> bool {
    for piece in text.chars().collect::<Vec<char>>().chunks(500_usize) {
        let piece: String = piece.iter().collect();
        if dispatch_chunk(root, text_chunk_at(attempt, &piece))
            .await
            .error
            .is_some()
        {
            return true;
        }
    }
    false
}

/// 分批喂入推理文本，返回是否命中。
async fn feed_thinking_until_abort(
    root: &cordis_plugin_sdk::Context,
    attempt: u32,
    text: &str,
) -> bool {
    for piece in text.chars().collect::<Vec<char>>().chunks(500_usize) {
        let piece: String = piece.iter().collect();
        if dispatch_chunk(root, thinking_chunk_at(attempt, &piece))
            .await
            .error
            .is_some()
        {
            return true;
        }
    }
    false
}

/// 重复同一条工具调用，返回是否命中。
async fn feed_tools_until_abort(root: &cordis_plugin_sdk::Context, calls: usize) -> bool {
    for index in 0_usize..calls {
        if dispatch_chunk(root, tool_chunk(index))
            .await
            .error
            .is_some()
        {
            return true;
        }
    }
    false
}

/// 会话里是否已经有某段反馈文案。
fn feedback_contains(
    fake_session: &support::FakeSession,
    session: &SessionId,
    needle: &str,
) -> bool {
    let view = fake_session.get_session_messages(session, None).unwrap();
    view.messages.iter().any(|message| match message {
        Message::User(body) => body.content.iter().any(|block| match block {
            MessageBlock::Text { text } => text.contains(needle),
            _ => false,
        }),
        _ => false,
    })
}

/// 场景：内容复读（Text 通道）→ 中止 → 续推要求重试 → 重试轮干净恢复。
#[tokio::test]
async fn scenario_content_text_loop_aborts_and_recovers() {
    let (_runtime, root, fake_session, service) = harness().await;
    let session = SessionId::from("bb-content-text");
    fake_session
        .create_session(CreateSessionParams {
            session_id: Some(session.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    dispatch_lifecycle(
        &root,
        lifecycle(&session, LoopLifecycleStage::BeforeTurnStart),
    )
    .await;

    assert!(
        feed_text_until_abort(&root, 1_u32, &repeated_sentence(100_usize)).await,
        "内容复读必须命中"
    );
    assert!(service.api.session_state(&session).content_detected);
    assert_eq!(
        service.api.session_state(&session).content_retry_count,
        1_u32
    );

    // 轮末：中止登记被消费，但重试许可保留，续推询问据此要求重试。
    dispatch_lifecycle(&root, lifecycle(&session, LoopLifecycleStage::AfterTurnEnd)).await;
    assert!(service.api.should_retry(&session));
    assert!(
        dispatch_continuation(
            &root,
            continuation_input(&session, "invalid_request", LoopErrorReason::HandlerFailed),
        )
        .await
        .is_continue,
        "命中复读后必须要求重试"
    );

    // 重试轮：反馈已注入，重试轮用正常输出干净结束 → 恢复。
    dispatch_lifecycle(
        &root,
        lifecycle(&session, LoopLifecycleStage::BeforeTurnStart),
    )
    .await;
    assert!(feedback_contains(
        &fake_session,
        &session,
        "Repetition detected in your previous output."
    ));
    assert!(
        !service.api.should_retry(&session),
        "重试轮开始后许可被清除"
    );
    assert!(
        !feed_text_until_abort(&root, 2_u32, "A normal, short answer.").await,
        "正常输出不应再中止"
    );
    dispatch_lifecycle(&root, lifecycle(&session, LoopLifecycleStage::AfterTurnEnd)).await;
    assert_eq!(
        service.api.session_state(&session).content_retry_count,
        0_u32,
        "干净轮后内容复读计数清零（自愈）"
    );
}

/// 场景：内容复读的 Thinking 通道同样参与检测并中止。
#[tokio::test]
async fn scenario_content_thinking_loop_aborts() {
    let (_runtime, root, fake_session, service) = harness().await;
    let session = SessionId::from("bb-content-thinking");
    fake_session
        .create_session(CreateSessionParams {
            session_id: Some(session.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    dispatch_lifecycle(
        &root,
        lifecycle(&session, LoopLifecycleStage::BeforeTurnStart),
    )
    .await;
    assert!(
        feed_thinking_until_abort(&root, 1_u32, &repeated_sentence(100_usize)).await,
        "推理通道的复读同样必须命中"
    );
    assert!(service.api.session_state(&session).content_detected);
}

/// 场景：工具复读（10 次相同调用）→ 中止 → 续推要求重试。
#[tokio::test]
async fn scenario_tool_call_loop_aborts_and_retries() {
    let (_runtime, root, fake_session, service) = harness().await;
    let session = SessionId::from("bb-tool-call");
    fake_session
        .create_session(CreateSessionParams {
            session_id: Some(session.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    dispatch_lifecycle(
        &root,
        lifecycle(&session, LoopLifecycleStage::BeforeTurnStart),
    )
    .await;
    assert!(
        feed_tools_until_abort(&root, 20_usize).await,
        "工具复读必须命中"
    );
    assert!(service.api.session_state(&session).tool_detected);
    dispatch_lifecycle(&root, lifecycle(&session, LoopLifecycleStage::AfterTurnEnd)).await;
    assert!(service.api.should_retry(&session));
    assert!(
        dispatch_continuation(
            &root,
            continuation_input(&session, "invalid_request", LoopErrorReason::HandlerFailed),
        )
        .await
        .is_continue
    );
}

/// 场景：L1 中止重试后再次复读 → L2 升级；L2 之后本轮次不再检测复读。
#[tokio::test]
async fn scenario_l2_escalation_parks_detection_for_the_turn() {
    let (_runtime, root, fake_session, service) = harness().await;
    let session = SessionId::from("bb-escalate");
    fake_session
        .create_session(CreateSessionParams {
            session_id: Some(session.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    dispatch_lifecycle(
        &root,
        lifecycle(&session, LoopLifecycleStage::BeforeTurnStart),
    )
    .await;
    assert!(feed_text_until_abort(&root, 1_u32, &repeated_sentence(100_usize)).await);
    dispatch_lifecycle(&root, lifecycle(&session, LoopLifecycleStage::AfterTurnEnd)).await;

    // 重试轮再次复读：L2 级别错误，反馈带上复读对象。
    dispatch_lifecycle(
        &root,
        lifecycle(&session, LoopLifecycleStage::BeforeTurnStart),
    )
    .await;
    assert!(feed_text_until_abort(&root, 2_u32, &repeated_sentence(100_usize)).await);
    assert_eq!(
        service.api.session_state(&session).content_retry_count,
        2_u32,
        "第二次命中升级为 L2"
    );
    dispatch_lifecycle(&root, lifecycle(&session, LoopLifecycleStage::AfterTurnEnd)).await;
    assert!(
        feedback_contains(&fake_session, &session, "The quick brown fox"),
        "L2 反馈注入复读对象"
    );
    // L2 之后仍要求重试（引擎允许同一错误两次重试），并置放养。
    assert!(service.api.should_retry(&session));
    assert!(service.api.session_state(&session).skip_detection);
    assert!(
        dispatch_continuation(
            &root,
            continuation_input(&session, "invalid_request", LoopErrorReason::HandlerFailed),
        )
        .await
        .is_continue,
        "L2 之后仍应重试一次"
    );

    // 重试轮（同一用户轮次）继续复读也不再中止：本用户轮次内检测已放养。
    dispatch_lifecycle(
        &root,
        lifecycle(&session, LoopLifecycleStage::BeforeTurnStart),
    )
    .await;
    assert!(
        !feed_text_until_abort(&root, 3_u32, &repeated_sentence(100_usize)).await,
        "L2 之后本用户轮次内不再检测复读"
    );
    assert_eq!(
        service.api.session_state(&session).content_retry_count,
        2_u32,
        "放养期间计数不再累加"
    );
    dispatch_lifecycle(&root, lifecycle(&session, LoopLifecycleStage::AfterTurnEnd)).await;

    // 新的用户输入重新武装检测：同一段复读再次命中。
    dispatch_lifecycle(
        &root,
        lifecycle(&session, LoopLifecycleStage::BeforeLoopStart),
    )
    .await;
    dispatch_lifecycle(
        &root,
        lifecycle(&session, LoopLifecycleStage::BeforeTurnStart),
    )
    .await;
    assert!(!service.api.session_state(&session).skip_detection);
    assert!(
        feed_text_until_abort(&root, 1_u32, &repeated_sentence(100_usize)).await,
        "新用户输入后检测重新生效"
    );
}

/// 场景：内容复读计数在一次干净轮后自愈；工具复读需要连续 15 轮。
#[tokio::test]
async fn scenario_self_heal_after_clean_turns() {
    let (_runtime, root, fake_session, service) = harness().await;
    let session = SessionId::from("bb-self-heal");
    fake_session
        .create_session(CreateSessionParams {
            session_id: Some(session.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    dispatch_lifecycle(
        &root,
        lifecycle(&session, LoopLifecycleStage::BeforeTurnStart),
    )
    .await;

    // 先触发一次内容复读与一次工具复读，各自留下重试计数。
    assert!(feed_text_until_abort(&root, 1_u32, &repeated_sentence(100_usize)).await);
    dispatch_lifecycle(&root, lifecycle(&session, LoopLifecycleStage::AfterTurnEnd)).await;
    assert_eq!(
        service.api.session_state(&session).content_retry_count,
        1_u32
    );
    assert!(feed_tools_until_abort(&root, 20_usize).await);
    dispatch_lifecycle(&root, lifecycle(&session, LoopLifecycleStage::AfterTurnEnd)).await;
    let state = service.api.session_state(&session);
    assert_eq!(state.tool_retry_count, 1_u32);

    // 一次干净轮：内容计数清零。
    dispatch_lifecycle(&root, lifecycle(&session, LoopLifecycleStage::AfterTurnEnd)).await;
    assert_eq!(
        service.api.session_state(&session).content_retry_count,
        0_u32,
        "内容复读一轮干净即自愈"
    );
    assert_eq!(
        service.api.session_state(&session).tool_retry_count,
        1_u32,
        "工具复读不因一轮干净而清零"
    );
    // 连续 15 轮非工具复读：工具计数清零。
    for _ in 0_usize..15_usize {
        dispatch_lifecycle(&root, lifecycle(&session, LoopLifecycleStage::AfterTurnEnd)).await;
    }
    let state = service.api.session_state(&session);
    assert_eq!(
        state.tool_retry_count, 0_u32,
        "连续非工具复读轮后工具计数清零"
    );
    assert!(
        state.non_tool_loop_turns < 15_u32,
        "自愈后计数从头累计，不应再达到阈值"
    );
}

/// 场景：命中时发布 `loop.detected` 领域事件（宿主据此投影公开 SSE）。
#[tokio::test]
async fn scenario_loop_detected_event_is_published() {
    use context_management_contracts::context::context_loopdetect::LoopDetectedEvent;
    use cordis_plugin_sdk::{Listener, ListenerOptions};

    let (_runtime, root, fake_session, service) = harness().await;
    let (run, _run_fiber) = support::plugin_run_context(&root).await;
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    run.on(Listener::<LoopDetectedEvent>::observer({
        let seen = Arc::clone(&seen);
        move |_, signal| {
            seen.lock()
                .unwrap()
                .push(signal.properties.level.as_str().to_owned());
            async { Ok(()) }
        }
    })
    .options(ListenerOptions::global()))
        .unwrap();
    let session = SessionId::from("bb-event");
    fake_session
        .create_session(CreateSessionParams {
            session_id: Some(session.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    dispatch_lifecycle(
        &root,
        lifecycle(&session, LoopLifecycleStage::BeforeTurnStart),
    )
    .await;
    assert!(feed_text_until_abort(&root, 1_u32, &repeated_sentence(100_usize)).await);
    wait_until(|| !seen.lock().unwrap().is_empty()).await;
    assert_eq!(seen.lock().unwrap().as_slice(), ["warning"]);
    let _ = service;
}

/// 场景：compact 请求来源命中只终止、不要求重试。
#[tokio::test]
async fn scenario_compact_source_terminates_without_retry() {
    use cac_llm_contracts::{ModelRequestBeforeEvent, ModelRequestBeforeOutput, ModelRequestView};
    use model_access_contracts::inference::{AdapterCall, CallMetadata, CallPurpose};

    let (_runtime, root, fake_session, service) = harness().await;
    let session = SessionId::from("bb-compact");
    fake_session
        .create_session(CreateSessionParams {
            session_id: Some(session.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    dispatch_lifecycle(
        &root,
        lifecycle(&session, LoopLifecycleStage::BeforeTurnStart),
    )
    .await;
    // 请求前：结构化载荷声明 compact 来源与 Agent。
    let mut metadata = CallMetadata::default();
    metadata.agent_id = Some(AGENT.to_owned());
    metadata.query_source = Some("compact".to_owned());
    let call = AdapterCall {
        messages: Vec::new(),
        system: Vec::new(),
        tools: Vec::new(),
        metadata,
        purpose: CallPurpose::Compaction,
        budget: None,
        task_budget: None,
        signal: CancellationToken::new(),
    };
    root.waterfall::<ModelRequestBeforeEvent, _, _>(
        cac_llm_contracts::ModelRequestBeforeArgs {
            model: support::model_ref("model-x"),
            purpose: CallPurpose::Compaction,
            attempt: 1_u32,
            request: ModelRequestView {
                method: "POST".to_owned(),
                path: "/v1/chat/completions".to_owned(),
                query: None,
                headers: Vec::new(),
                body: Vec::new(),
                streaming: true,
            },
            call: Some(call),
            cancellation: CancellationToken::new(),
        },
        |_| async {
            Ok::<_, cordis_plugin_sdk::CallbackError>(ModelRequestBeforeOutput::default())
        },
    )
    .await
    .unwrap();

    assert!(feed_text_until_abort(&root, 1_u32, &repeated_sentence(100_usize)).await);
    dispatch_lifecycle(&root, lifecycle(&session, LoopLifecycleStage::AfterTurnEnd)).await;
    assert!(
        !service.api.should_retry(&session),
        "compact 轮命中不得要求重试"
    );
    assert!(service.api.session_state(&session).skip_detection);
}

/// 场景：新用户输入（`BeforeLoopStart`）清理本轮中间态，但保留重试计数。
#[tokio::test]
async fn scenario_new_input_resets_per_turn_state() {
    let (_runtime, root, fake_session, service) = harness().await;
    let session = SessionId::from("bb-new-input");
    fake_session
        .create_session(CreateSessionParams {
            session_id: Some(session.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    dispatch_lifecycle(
        &root,
        lifecycle(&session, LoopLifecycleStage::BeforeTurnStart),
    )
    .await;
    assert!(feed_text_until_abort(&root, 1_u32, &repeated_sentence(100_usize)).await);
    assert!(service.api.session_state(&session).content_detected);
    dispatch_lifecycle(
        &root,
        lifecycle(&session, LoopLifecycleStage::BeforeLoopStart),
    )
    .await;
    let state = service.api.session_state(&session);
    assert!(!state.content_detected, "新输入清掉本轮命中缓存");
    assert_eq!(state.content_retry_count, 1_u32, "重试计数保留");
}

/// 场景：两个 Agent 并发时按 Agent 归属到各自会话，互不串台。
#[tokio::test]
async fn scenario_two_agents_stay_isolated() {
    let (_runtime, root, fake_session, service) = harness().await;
    let first = SessionId::from("bb-iso-a");
    let second = SessionId::from("bb-iso-b");
    for session in [&first, &second] {
        fake_session
            .create_session(CreateSessionParams {
                session_id: Some(session.clone()),
                ..Default::default()
            })
            .await
            .unwrap();
    }
    dispatch_lifecycle(
        &root,
        lifecycle(&first, LoopLifecycleStage::BeforeTurnStart),
    )
    .await;
    // 第二个会话的轮次开始会重绑同一个 Agent；这里用不同 Agent 标识模拟并发实例。
    let mut second_hook = lifecycle(&second, LoopLifecycleStage::BeforeTurnStart);
    second_hook.payload.agent_context = Arc::new(AgentContext {
        agent_id: AgentId::new("agent-loopdetect-b"),
        ..Default::default()
    });
    dispatch_lifecycle(&root, second_hook).await;

    // A 会话命中：只中止 A，B 的会话状态不受影响。
    assert!(feed_text_until_abort(&root, 1_u32, &repeated_sentence(100_usize)).await);
    assert!(service.api.session_state(&first).content_detected);
    assert!(!service.api.session_state(&second).content_detected);
    assert!(!service.api.should_retry(&second));
    // B 的 Agent 用正常输出：不命中。
    let mut normal = text_chunk_at(1_u32, "A normal, short answer.");
    normal.agent_id = Some("agent-loopdetect-b".to_owned());
    assert!(dispatch_chunk(&root, normal).await.error.is_none());
    assert!(!service.api.session_state(&second).content_detected);
    assert_eq!(
        service.api.session_state(&second).content_retry_count,
        0_u32,
        "B 会话不应被 A 的命中影响"
    );
}

/// 场景：分片自带 `session_id` 时直接按会话归因，不再依赖 Agent 绑定。
#[tokio::test]
async fn scenario_session_id_routes_without_agent_binding() {
    let (_runtime, root, fake_session, service) = harness().await;
    let session = SessionId::from("bb-session-id");
    fake_session
        .create_session(CreateSessionParams {
            session_id: Some(session.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    // 没有轮次开始事件、没有 Agent 绑定，仅凭分片里的 session_id 归因。
    let mut aborted = false;
    for piece in repeated_sentence(100_usize)
        .chars()
        .collect::<Vec<char>>()
        .chunks(500_usize)
    {
        let piece: String = piece.iter().collect();
        let mut chunk = text_chunk_at(1_u32, &piece);
        chunk.session_id = Some(session.to_string());
        if dispatch_chunk(&root, chunk).await.error.is_some() {
            aborted = true;
            break;
        }
    }
    assert!(aborted, "只带 session_id 也必须命中");
    assert!(service.api.session_state(&session).content_detected);
    assert!(service.api.should_retry(&session));

    // 会话标识优先于 Agent 绑定：Agent 绑在 A，分片声明 B，则归到 B。
    let bound = SessionId::from("bb-session-bound");
    fake_session
        .create_session(CreateSessionParams {
            session_id: Some(bound.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    dispatch_lifecycle(
        &root,
        lifecycle(&bound, LoopLifecycleStage::BeforeTurnStart),
    )
    .await;
    let target = SessionId::from("bb-session-target");
    fake_session
        .create_session(CreateSessionParams {
            session_id: Some(target.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    let mut routed = false;
    for piece in repeated_sentence(100_usize)
        .chars()
        .collect::<Vec<char>>()
        .chunks(500_usize)
    {
        let piece: String = piece.iter().collect();
        let mut chunk = text_chunk_at(2_u32, &piece);
        chunk.session_id = Some(target.to_string());
        if dispatch_chunk(&root, chunk).await.error.is_some() {
            routed = true;
            break;
        }
    }
    assert!(routed);
    assert!(
        service.api.session_state(&target).content_detected,
        "分片按自身 session_id 归到 target"
    );
    assert!(
        !service.api.session_state(&bound).content_detected,
        "不应落到 Agent 绑定的会话上"
    );
}
