//! compact-reactive 的 Cordis 适配：超限续推询问触发响应式压缩、仅响应式模式接管手动压缩。
//!
// TODO(compact-reactive): 本文件直接发布续推询问来驱动响应式压缩。真实路径上 agent-runtime
// 只在超限失败带有已知用量时才发布该询问，不带用量的超限（本地窗口校验拒绝、上游 413）
// 不会到达响应式压缩，这一类场景没有测试覆盖。

mod support;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agent_runtime_contracts::execution_and_scheduling::{
    Continuation, ErrorPhase, LoopError, LoopErrorReason, RunId, TurnSummary,
};
use codeagent_plugin_session_management::plugin::codeagent::compact_reactive::CompactReactivePlugin;
use context_management_contracts::BoxFuture;
use context_management_contracts::session::Message;
use context_management_contracts::session::MessageRevision;
use context_management_contracts::session_management::compact::{
    CompactApi, CompactEngine, CompactError, CompactManualRequestedArgs,
    CompactManualRequestedDecision, CompactRequest, CompactTrigger, CompactionCommitted,
    CompactionDelta, CompactionEndReason, CompactionEnded, CompactionFailure, CompactionStarted,
};
use context_management_contracts::session_management::service::compact::{
    CompactManualRequestedEvent, CompactService, CompactionDeltaEvent, CompactionEndedEvent,
    CompactionStartedEvent,
};
use cordis_plugin_sdk::sdk::FunctionPlugin;
use cordis_plugin_sdk::{
    Context, Listener, ListenerOptions, PluginRunContext, ResourceError, Runtime,
};
use core_contracts::{SessionId, TurnId};
use support::window_model::mount_window_model;

use agent_runtime_contracts::services::execution_and_scheduling::events::{
    LoopContinuationWaterfall, LoopStageEvent,
};
use agent_runtime_contracts::services::execution_and_scheduling::loop_events::LoopContinuationInput;
use agent_runtime_contracts::services::execution_and_scheduling::{
    LoopStage, LoopStageNotification,
};
use context_management_contracts::session::{SessionCloseReason, SessionClosedPayload};
use context_management_contracts::session::service::SessionClosedEvent;

const SESSION: &str = "s";
const RETRY_SOURCE: &str = "compact-reactive";
const RETRY_REASON: &str = "reactive_compact_retry";
const ERROR_MARKER: &str = "SECRET-ERROR-MARKER-7f3a";
const SUMMARY_MARKER: &str = "SECRET-SUMMARY-MARKER-91c0";

fn continuation(is_continue: bool, source: &str, reason: &str) -> Continuation {
    Continuation {
        is_continue,
        source: source.to_owned(),
        reason: reason.to_owned(),
        input: None,
    }
}

fn downstream() -> Continuation {
    continuation(false, "test", "chain_end")
}

fn retry() -> Continuation {
    continuation(true, RETRY_SOURCE, RETRY_REASON)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FakeResult {
    Success,
    Aborted,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RequestRecord {
    /// `true` 表示经 `request_compaction`（提交），`false` 表示经 `generate_summary`（只生成）。
    committed: bool,
    trigger: CompactTrigger,
    model: String,
    instructions: Option<String>,
}

#[derive(Clone)]
struct FakeCompact {
    requests: Arc<Mutex<Vec<RequestRecord>>>,
    result: Arc<Mutex<FakeResult>>,
    gate: Arc<Mutex<Option<tokio::sync::oneshot::Receiver<()>>>>,
}

impl FakeCompact {
    fn requests(&self) -> Vec<RequestRecord> {
        self.requests.lock().unwrap().clone()
    }

    fn record(&self, request: &CompactRequest, committed: bool) {
        self.requests.lock().unwrap().push(RequestRecord {
            committed,
            trigger: request.trigger,
            model: request.model.model_id.clone(),
            instructions: request.custom_instructions.clone(),
        });
    }

    fn committed(&self, operation_id: &str) -> Result<CompactionCommitted, CompactionFailure> {
        match *self.result.lock().unwrap() {
            FakeResult::Success => Ok(CompactionCommitted {
                revision: MessageRevision {
                    revision_id: "2".to_owned(),
                },
                operation_id: operation_id.to_owned(),
                summary_text: SUMMARY_MARKER.to_owned(),
                trigger: CompactTrigger::Reactive,
                pre_tokens: 0,
                messages_summarized: 2,
                preserved_segment: false,
            }),
            FakeResult::Aborted => Err(CompactionFailure::Aborted {
                operation_id: operation_id.to_owned(),
            }),
            FakeResult::Failed => Err(CompactionFailure::Failed {
                error: ERROR_MARKER.to_owned(),
                operation_id: operation_id.to_owned(),
            }),
        }
    }

    fn summary(&self) -> Result<String, CompactError> {
        match *self.result.lock().unwrap() {
            FakeResult::Success => Ok(SUMMARY_MARKER.to_owned()),
            FakeResult::Aborted => Err(CompactError::Aborted),
            FakeResult::Failed => Err(CompactError::Engine(ERROR_MARKER.to_owned())),
        }
    }
}

impl CompactApi for FakeCompact {
    fn request_compaction<'a>(
        &'a self,
        _session_id: &'a SessionId,
        request: CompactRequest,
    ) -> BoxFuture<'a, Result<CompactionCommitted, CompactionFailure>> {
        self.record(&request, true);
        let outcome = self.committed(&request.operation_id);
        let gate = self.gate.lock().unwrap().take();
        Box::pin(async move {
            if let Some(gate) = gate {
                let _ = gate.await;
            }
            outcome
        })
    }

    fn generate_summary<'a>(
        &'a self,
        _session_id: &'a SessionId,
        request: CompactRequest,
    ) -> BoxFuture<'a, Result<String, CompactError>> {
        self.record(&request, false);
        let summary = self.summary();
        Box::pin(async move { summary })
    }

    fn register_engine(&self, _engine: Box<dyn CompactEngine>) -> Result<(), CompactError> {
        Ok(())
    }
}

fn messages(count: usize) -> Vec<Message> {
    let mut messages = Vec::new();
    for index in 0..count {
        messages.push(support::user_message(
            &format!("m{index}"),
            &format!("message {index}"),
        ));
    }
    messages
}

struct Harness {
    _runtime: Runtime,
    root: Context,
    compact: FakeCompact,
    started: Arc<Mutex<Vec<CompactionStarted>>>,
    deltas: Arc<Mutex<Vec<CompactionDelta>>>,
    ended: Arc<Mutex<Vec<CompactionEnded>>>,
}

async fn harness(message_count: usize, result: FakeResult, with_model: bool) -> Harness {
    let (runtime, root) = support::runtime();
    let session = support::FakeSession::new();
    let session_id = SessionId::from(SESSION);
    session.register(&session_id);
    session.set_messages(messages(message_count));
    root.plugin(support::FakeSessionPlugin, Arc::new(session))
        .await
        .unwrap();
    if with_model {
        mount_window_model(&root, 200_000).await;
    }
    let compact = mount_compact(&root, result).await;
    let started = mount_started_listener(&root).await;
    let deltas = mount_delta_listener(&root).await;
    let ended = mount_ended_listener(&root).await;
    root.plugin(CompactReactivePlugin, ()).await.unwrap();
    Harness {
        _runtime: runtime,
        root,
        compact,
        started,
        deltas,
        ended,
    }
}

async fn mount_compact(root: &Context, result: FakeResult) -> FakeCompact {
    let compact = FakeCompact {
        requests: Arc::default(),
        result: Arc::new(Mutex::new(result)),
        gate: Arc::default(),
    };
    let captured = Arc::new(compact.clone());
    root.plugin(
        FunctionPlugin::new("test.compact", move |run: PluginRunContext, _: Arc<()>| {
            let captured = (*captured).clone();
            async move {
                run.provide(Arc::new(CompactService {
                    api: Box::new(captured),
                }))?;
                Ok::<_, ResourceError>(())
            }
        }),
        (),
    )
    .await
    .unwrap();
    compact
}

async fn mount_started_listener(root: &Context) -> Arc<Mutex<Vec<CompactionStarted>>> {
    let started = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&started);
    root.plugin(
        FunctionPlugin::new(
            "test.compaction-started",
            move |run: PluginRunContext, _: Arc<()>| {
                let captured = Arc::clone(&captured);
                async move {
                    run.on(
                        Listener::<CompactionStartedEvent>::observer(move |_, args| {
                            captured.lock().unwrap().push(args);
                            async { Ok(()) }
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
    started
}

async fn mount_delta_listener(root: &Context) -> Arc<Mutex<Vec<CompactionDelta>>> {
    let deltas = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&deltas);
    root.plugin(
        FunctionPlugin::new(
            "test.compaction-delta",
            move |run: PluginRunContext, _: Arc<()>| {
                let captured = Arc::clone(&captured);
                async move {
                    run.on(Listener::<CompactionDeltaEvent>::observer(move |_, args| {
                        captured.lock().unwrap().push(args);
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
    deltas
}

async fn mount_ended_listener(root: &Context) -> Arc<Mutex<Vec<CompactionEnded>>> {
    let ended = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&ended);
    root.plugin(
        FunctionPlugin::new(
            "test.compaction-ended",
            move |run: PluginRunContext, _: Arc<()>| {
                let captured = Arc::clone(&captured);
                async move {
                    run.on(Listener::<CompactionEndedEvent>::observer(move |_, args| {
                        captured.lock().unwrap().push(args);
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
    ended
}

/// 构造一次续推询问：`reason` 为 `Some` 时本轮带该错误原因。
fn ask(turn: &str, reason: Option<LoopErrorReason>) -> LoopContinuationInput {
    LoopContinuationInput {
        session_id: SessionId::from(SESSION),
        run_id: RunId::new("r"),
        turn: TurnSummary {
            turn_id: TurnId::new(turn),
            ..TurnSummary::default()
        },
        turn_count: 1,
        tool_call_count: 0,
        error: reason.map(|reason| LoopError {
            turn_id: Some(TurnId::new(turn)),
            phase: ErrorPhase::ModelRequest,
            reason,
            message: "model request failed".to_owned(),
            retryable: false,
        }),
    }
}

async fn run_ask(root: &Context, downstream: Continuation) -> Continuation {
    let input = ask("t1", Some(LoopErrorReason::ContextLimitExceeded));
    let downstream = Arc::new(std::sync::Mutex::new(downstream));
    root.waterfall::<LoopContinuationWaterfall, _, _>(input, move |_| {
        let downstream = downstream.lock().unwrap().clone();
        async move { Ok(downstream) }
    })
    .await
    .unwrap()
}

/// 按运行时 `emit_stage` 的形状发布一条轮次阶段通知：`Finalized` 带当前轮次标识，`LoopEnd`
/// 不带轮次标识。
fn emit_stage(root: &Context, stage: LoopStage) {
    let turn_id = matches!(stage, LoopStage::Finalized { .. }).then(|| TurnId::new("t1"));
    let notification = LoopStageNotification {
        session_id: SessionId::from(SESSION),
        run_id: RunId::new("r"),
        turn_id,
        stage,
    };
    root.emit::<LoopStageEvent>(support::agent_runtime_events::stage_event(notification))
        .unwrap();
}

/// SDV for 轮次结束清理：同一轮成功压缩后收到 `Finalized` 阶段，再次询问能重新触发压缩。
///
/// # Brief
/// 以轮次 `t1` 询问并成功压缩，发布阶段为 `Finalized` 的轮次阶段事件，再以同一轮次 `t1`
/// 询问，断言压缩请求 2 次、两次的回答都是继续本轮。
#[tokio::test]
async fn finalized_stage_clears_the_turn_so_the_same_turn_can_compact_again() {
    let harness = harness(2, FakeResult::Success, true).await;

    let first = run_ask(&harness.root, downstream()).await;
    emit_stage(
        &harness.root,
        LoopStage::Finalized {
            finalize_complete: true,
            succeeded: true,
            stop_reason: None,
        },
    );
    let second = run_ask(&harness.root, downstream()).await;

    assert_eq!(first, retry());
    assert_eq!(second, retry());
    assert_eq!(harness.compact.requests().len(), 2);
}

/// SDV for 会话关闭清理：发布 `session.closed` 后，同一轮次再次询问能重新触发压缩。
///
/// # Brief
/// 以轮次 `t1` 询问并成功压缩，发布该会话的 `session.closed`，再以同一轮次 `t1` 询问，
/// 断言压缩请求 2 次、两次的回答都是继续本轮。
#[tokio::test]
async fn session_closed_clears_the_turn_so_the_same_turn_can_compact_again() {
    let harness = harness(2, FakeResult::Success, true).await;

    let first = run_ask(&harness.root, downstream()).await;
    harness
        .root
        .emit::<SessionClosedEvent>(SessionClosedPayload {
            session_id: SessionId::from(SESSION),
            cwd: None,
            reason: SessionCloseReason::Other,
        })
        .unwrap();
    let second = run_ask(&harness.root, downstream()).await;

    assert_eq!(first, retry());
    assert_eq!(second, retry());
    assert_eq!(harness.compact.requests().len(), 2);
}

/// SDV for 超限续推询问：压缩成功后回答继续本轮。
///
/// # Brief
/// 发布错误原因为超限的续推询问，断言压缩请求 1 次且触发来源为响应式，回答为继续。
#[tokio::test]
async fn context_limit_error_requests_reactive_compaction_and_continues() {
    let harness = harness(2, FakeResult::Success, true).await;

    let answer = run_ask(&harness.root, downstream()).await;

    assert_eq!(
        harness.compact.requests(),
        vec![RequestRecord {
            committed: true,
            trigger: CompactTrigger::Reactive,
            model: "model-a".to_owned(),
            instructions: None,
        }]
    );
    assert_eq!(answer, retry());
}

/// SDV for 非超限错误：不触发压缩，回答与下游决定相同。
///
/// # Brief
/// 发布错误原因为 `HandlerFailed` 的续推询问，断言压缩请求 0 次且回答与下游决定相同。
#[tokio::test]
async fn other_error_does_not_request_compaction() {
    let harness = harness(2, FakeResult::Success, true).await;
    let answer = harness
        .root
        .waterfall::<LoopContinuationWaterfall, _, _>(
            ask("t1", Some(LoopErrorReason::HandlerFailed)),
            |_| async move { Ok(downstream()) },
        )
        .await
        .unwrap();

    assert!(harness.compact.requests().is_empty());
    assert_eq!(answer, downstream());
}

/// SDV for 会话消息不足：不触发压缩，也不发布过程事件。
///
/// # Brief
/// 会话只有 1 条消息时发布超限续推询问，断言压缩请求 0 次、过程事件 0 条、回答与下游决定相同。
#[tokio::test]
async fn too_few_messages_does_not_request_compaction() {
    let harness = harness(1, FakeResult::Success, true).await;

    let answer = run_ask(&harness.root, downstream()).await;

    assert!(harness.compact.requests().is_empty());
    assert!(harness.started.lock().unwrap().is_empty());
    assert!(harness.deltas.lock().unwrap().is_empty());
    assert!(harness.ended.lock().unwrap().is_empty());
    assert_eq!(answer, downstream());
}

/// SDV for 解析不到模型：不触发压缩，回答与下游决定相同，不 panic。
///
/// # Brief
/// 不挂载模型运行时，发布超限续推询问，断言压缩请求 0 次且回答与下游决定相同。
#[tokio::test]
async fn missing_model_does_not_request_compaction() {
    let harness = harness(2, FakeResult::Success, false).await;

    let answer = run_ask(&harness.root, downstream()).await;

    assert!(harness.compact.requests().is_empty());
    assert_eq!(answer, downstream());
}

/// SDV for 防循环：同一轮内第二次超限不再触发压缩。
///
/// # Brief
/// 以轮次 `t1` 连续发布两次超限续推询问，断言压缩请求 1 次，第二次的回答与下游决定相同。
#[tokio::test]
async fn second_context_limit_in_same_turn_is_skipped() {
    let harness = harness(2, FakeResult::Success, true).await;

    let first = run_ask(&harness.root, downstream()).await;
    let second = run_ask(&harness.root, downstream()).await;

    assert_eq!(first, retry());
    assert_eq!(harness.compact.requests().len(), 1);
    assert_eq!(second, downstream());
}

/// SDV for 防循环：压缩进行中又收到一次续推询问时不重复触发。
///
/// # Brief
/// 压缩服务收到请求后暂不返回，同一会话并发发布两次超限续推询问，断言压缩请求 1 次，
/// 先返回的询问的回答与下游决定相同。
#[tokio::test]
async fn concurrent_asks_trigger_only_one_compaction() {
    let harness = harness(2, FakeResult::Success, true).await;
    let (release, gate) = tokio::sync::oneshot::channel();
    *harness.compact.gate.lock().unwrap() = Some(gate);

    // 两个询问各自作为独立任务发布：先进入的在压缩返回前一直等待，后进入的应直接返回。
    let first_root = harness.root.clone();
    let second_root = harness.root.clone();
    let first = tokio::spawn(async move { run_ask(&first_root, downstream()).await });
    let second = tokio::spawn(async move { run_ask(&second_root, downstream()).await });
    // 压缩请求登记后再放行：此前压缩服务一直暂挂。
    let deadline = Instant::now() + Duration::from_secs(5);
    while harness.compact.requests().is_empty() {
        assert!(
            Instant::now() < deadline,
            "the first ask must request a compaction"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    release.send(()).unwrap();
    let first = first.await.unwrap();
    let second = second.await.unwrap();

    assert_eq!(harness.compact.requests().len(), 1);
    // 一个询问等压缩完成后回答继续重试，另一个直接把下游决定原样返回。
    assert_ne!(first, second);
    assert!(
        first == retry() || second == retry(),
        "one ask must answer the retry"
    );
    assert!(
        first == downstream() || second == downstream(),
        "one ask must return the downstream decision"
    );
}

/// SDV for 压缩失败：发布带错误的结束事件，回答与下游决定相同。
///
/// # Brief
/// 压缩服务返回失败，发布超限续推询问，断言 `ended` 1 条、原因为 `Auto`、`error` 非空，
/// 回答与下游决定相同。
#[tokio::test]
async fn failed_reactive_compaction_publishes_ended_with_error() {
    let harness = harness(2, FakeResult::Failed, true).await;

    let answer = run_ask(&harness.root, downstream()).await;

    let ended = harness.ended.lock().unwrap();
    assert_eq!(ended.len(), 1);
    assert_eq!(ended[0].reason, CompactionEndReason::Auto);
    assert!(ended[0].error.is_some());
    assert_eq!(answer, downstream());
}

/// SDV for 压缩被中止：结束事件不带错误，没有摘要增量。
///
/// # Brief
/// 压缩服务返回中止，发布超限续推询问，断言 `ended` 1 条、原因为 `Aborted`、`error` 为空，
/// `delta` 0 条，回答与下游决定相同。
#[tokio::test]
async fn aborted_reactive_compaction_publishes_aborted_without_error() {
    let harness = harness(2, FakeResult::Aborted, true).await;

    let answer = run_ask(&harness.root, downstream()).await;

    assert_eq!(harness.deltas.lock().unwrap().len(), 0);
    let ended = harness.ended.lock().unwrap();
    assert_eq!(ended.len(), 1);
    assert_eq!(ended[0].reason, CompactionEndReason::Aborted);
    assert_eq!(ended[0].error, None);
    assert_eq!(answer, downstream());
}

/// SDV for 压缩成功：开始、摘要增量、结束各发布一条且操作标识相同。
///
/// # Brief
/// 压缩服务返回成功，发布超限续推询问，断言 `started`、`delta`、`ended` 各 1 条、
/// 操作标识相同，`ended` 的触发来源为响应式。
#[tokio::test]
async fn successful_reactive_compaction_publishes_started_delta_ended_once() {
    let harness = harness(2, FakeResult::Success, true).await;

    run_ask(&harness.root, downstream()).await;

    let started = harness.started.lock().unwrap();
    let deltas = harness.deltas.lock().unwrap();
    let ended = harness.ended.lock().unwrap();
    assert_eq!(started.len(), 1);
    assert_eq!(started[0].trigger, CompactTrigger::Reactive);
    assert_eq!(deltas.len(), 1);
    assert_eq!(deltas[0].text, SUMMARY_MARKER);
    assert_eq!(ended.len(), 1);
    assert_eq!(ended[0].trigger, CompactTrigger::Reactive);
    assert_eq!(ended[0].operation_id, started[0].operation_id);
    assert_eq!(deltas[0].operation_id, started[0].operation_id);
}

/// 发布一次手动压缩 hook，返回决策种类：`"continue"`、`"use_result"`，或以错误结束时的
/// `"error"`。
async fn ask_manual(root: &Context, instructions: Option<&str>) -> &'static str {
    let decision = root
        .waterfall::<CompactManualRequestedEvent, _, _>(
            CompactManualRequestedArgs {
                session_id: SessionId::from(SESSION),
                trigger: CompactTrigger::Manual,
                custom_instructions: instructions.map(str::to_owned),
                interceptable: true,
            },
            |_| async move { Ok(CompactManualRequestedDecision::Continue) },
        )
        .await;
    match decision {
        Ok(CompactManualRequestedDecision::Continue) => "continue",
        Ok(CompactManualRequestedDecision::UseCompactionResult(_)) => "use_result",
        Err(_) => "error",
    }
}

/// SDV for 仅响应式模式：开关开启时手动压缩被接管，自定义指令原样传给摘要生成。
///
/// # Brief
/// 把 `CODEAGENT_FORCE_REACTIVE_ONLY` 设为 `1`，发布带自定义指令的手动压缩 hook，断言
/// 摘要生成 1 次、触发来源为响应式、自定义指令原样传入，决策为使用响应式压缩结果。
#[tokio::test]
async fn manual_request_is_taken_over_in_reactive_only_mode() {
    let _env = support::env_lock::env_lock();
    let harness = harness(2, FakeResult::Success, true).await;
    // SAFETY: 本用例持有环境变量锁，串行改动进程级开关。
    unsafe { std::env::set_var("CODEAGENT_FORCE_REACTIVE_ONLY", "1") };

    let decision = ask_manual(&harness.root, Some("聚焦接口")).await;
    // SAFETY: 同上；在断言前恢复，避免影响后续用例。
    unsafe { std::env::remove_var("CODEAGENT_FORCE_REACTIVE_ONLY") };

    assert_eq!(decision, "use_result");
    assert_eq!(
        harness.compact.requests(),
        vec![RequestRecord {
            committed: false,
            trigger: CompactTrigger::Reactive,
            model: "model-a".to_owned(),
            instructions: Some("聚焦接口".to_owned()),
        }]
    );
}

/// SDV for 仅响应式模式：开关关闭时手动压缩走原有路径。
///
/// # Brief
/// 不设置 `CODEAGENT_FORCE_REACTIVE_ONLY`，发布手动压缩 hook，断言决策为继续、压缩请求 0 次。
#[tokio::test]
async fn manual_request_continues_when_reactive_only_mode_is_off() {
    let _env = support::env_lock::env_lock();
    // SAFETY: 本用例持有环境变量锁，串行改动进程级开关。
    unsafe { std::env::remove_var("CODEAGENT_FORCE_REACTIVE_ONLY") };
    let harness = harness(2, FakeResult::Success, true).await;

    let decision = ask_manual(&harness.root, None).await;

    assert_eq!(decision, "continue");
    assert!(harness.compact.requests().is_empty());
}

/// SDV for 仅响应式模式：响应式路径生成失败时不回退，事件以错误结束。
///
/// # Brief
/// 开关开启且摘要生成返回失败，发布手动压缩 hook，断言事件以错误结束，`ended` 1 条且带
/// 错误信息。
#[tokio::test]
async fn manual_request_fails_without_fallback_when_reactive_compaction_fails() {
    let _env = support::env_lock::env_lock();
    let harness = harness(2, FakeResult::Failed, true).await;
    // SAFETY: 本用例持有环境变量锁，串行改动进程级开关。
    unsafe { std::env::set_var("CODEAGENT_FORCE_REACTIVE_ONLY", "1") };

    let decision = ask_manual(&harness.root, None).await;
    // SAFETY: 同上；在断言前恢复，避免影响后续用例。
    unsafe { std::env::remove_var("CODEAGENT_FORCE_REACTIVE_ONLY") };

    assert_eq!(decision, "error");
    let ended = harness.ended.lock().unwrap();
    assert_eq!(ended.len(), 1);
    assert!(ended[0].error.is_some());
}

/// SDV for 仅响应式模式：响应式路径生成被中止时不回退，事件以错误结束。
///
/// # Brief
/// 开关开启且摘要生成返回中止，发布手动压缩 hook，断言事件以错误结束，`ended` 1 条、
/// 原因为 `Aborted`、不带错误信息。
#[tokio::test]
async fn manual_request_errors_without_fallback_when_reactive_compaction_aborts() {
    let _env = support::env_lock::env_lock();
    let harness = harness(2, FakeResult::Aborted, true).await;
    // SAFETY: 本用例持有环境变量锁，串行改动进程级开关。
    unsafe { std::env::set_var("CODEAGENT_FORCE_REACTIVE_ONLY", "1") };

    let decision = ask_manual(&harness.root, None).await;
    // SAFETY: 同上；在断言前恢复，避免影响后续用例。
    unsafe { std::env::remove_var("CODEAGENT_FORCE_REACTIVE_ONLY") };

    assert_eq!(decision, "error");
    let ended = harness.ended.lock().unwrap();
    assert_eq!(ended.len(), 1);
    assert_eq!(ended[0].reason, CompactionEndReason::Aborted);
    assert_eq!(ended[0].error, None);
}

/// SDV for 仅响应式模式：接管成功时不发布 `delta` 与成功的 `ended`。
///
/// # Brief
/// 开关开启，发布手动压缩 hook，断言决策为使用响应式压缩结果，`started` 1 条，`delta` 与
/// `ended` 都是 0 条：成功事件由压缩主流程在提交成功之后发布。
#[tokio::test]
async fn manual_request_publishes_no_success_events_before_commit() {
    let _env = support::env_lock::env_lock();
    let harness = harness(2, FakeResult::Success, true).await;
    // SAFETY: 本用例持有环境变量锁，串行改动进程级开关。
    unsafe { std::env::set_var("CODEAGENT_FORCE_REACTIVE_ONLY", "1") };

    let decision = ask_manual(&harness.root, None).await;
    // SAFETY: 同上；在断言前恢复，避免影响后续用例。
    unsafe { std::env::remove_var("CODEAGENT_FORCE_REACTIVE_ONLY") };

    assert_eq!(decision, "use_result");
    assert_eq!(harness.started.lock().unwrap().len(), 1);
    assert_eq!(
        harness.started.lock().unwrap()[0].trigger,
        CompactTrigger::Reactive
    );
    assert_eq!(harness.deltas.lock().unwrap().len(), 0);
    assert_eq!(harness.ended.lock().unwrap().len(), 0);
}

/// SDV for 日志脱敏：失败时的日志行不含错误正文，也不含摘要正文。
///
/// # Brief
/// 压缩服务返回带标记文本的失败，采集目标为响应式插件的日志行，断言都不包含该标记文本，
/// 且至少有一行记录了错误种类。
#[tokio::test]
async fn log_lines_never_contain_summary_or_error_text() {
    let harness = harness(2, FakeResult::Failed, true).await;
    let captured: Arc<Mutex<Vec<String>>> = Arc::default();
    let subscriber = capturing_subscriber(Arc::clone(&captured));
    // 插件的日志经 Cordis 的执行器线程发出，线程局部的默认订阅器收不到；本目录只有这一个
    // 用例采集日志，因此装成进程级全局订阅器。全局订阅器只能设置一次，重复设置时沿用已有的。
    let _ = tracing::subscriber::set_global_default(subscriber);

    run_ask(&harness.root, downstream()).await;

    let lines = captured.lock().unwrap().clone();
    assert!(
        lines.iter().any(|line| line.contains("compact_reactive")),
        "the reactive plugin must log its failure: {lines:?}"
    );
    for line in &lines {
        assert!(!line.contains(ERROR_MARKER), "error text leaked: {line}");
        assert!(
            !line.contains(SUMMARY_MARKER),
            "summary text leaked: {line}"
        );
    }
}

/// 只记录目标以 `codeagent_compact_reactive` 开头的日志行；正文取 `message` 字段。
#[derive(Clone, Default)]
struct ReactiveLogs {
    targets: Arc<Mutex<Vec<String>>>,
    lines: Arc<Mutex<Vec<String>>>,
}

impl ReactiveLogs {
    fn new(lines: Arc<Mutex<Vec<String>>>) -> Self {
        Self {
            targets: Arc::default(),
            lines,
        }
    }
}

impl tracing::Subscriber for ReactiveLogs {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        metadata.target().starts_with("codeagent_compact_reactive")
    }

    fn new_span(&self, _attributes: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        if !self.enabled(event.metadata()) {
            return;
        }
        let mut fields = AllFields {
            text: format!("{} ", event.metadata().target()),
        };
        event.record(&mut fields);
        let mut targets = self.targets.lock().unwrap();
        targets.push(event.metadata().target().to_owned());
        self.lines.lock().unwrap().push(fields.text);
    }

    fn enter(&self, _span: &tracing::span::Id) {}

    fn exit(&self, _span: &tracing::span::Id) {}
}

struct AllFields {
    text: String,
}

impl tracing::field::Visit for AllFields {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            self.text.push_str(&format!("{value:?} "));
        } else {
            // 属性只记录字段名：值可能是会话标识等自由文本，脱敏断言只看正文与错误码。
            self.text.push_str(&format!("{:?}=… ", field.name()));
        }
    }
}

fn capturing_subscriber(lines: Arc<Mutex<Vec<String>>>) -> ReactiveLogs {
    ReactiveLogs::new(lines)
}
