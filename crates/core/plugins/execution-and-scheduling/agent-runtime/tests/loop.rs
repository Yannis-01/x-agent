//! 用可控的阶段服务与扩展验证轮次执行顺序、预算结算和取消竞争。

use agent_runtime_contracts::execution_and_scheduling::*;
use agent_runtime_contracts::services::execution_and_scheduling::events::{
    LoopContinuationWaterfall, LoopLifecycleWaterfall, LoopLlmRequestPreArgs,
    LoopLlmRequestPreWaterfall, LoopPhaseWaterfall, LoopStageEvent,
};
use agent_runtime_contracts::services::execution_and_scheduling::*;
use codeagent_plugin_agent_runtime::v2::loop_runtime::*;
use cordis_plugin_sdk::{CallbackError, Event, Listener, PluginRunContext};
use core_contracts::{CancellationToken, ErrorCategory, ModelFailure, ModelFailureDetail, TurnId};
use futures_util::stream;
use model_access_contracts::inference::{
    self, AdapterCall, AdapterMessage, Chunk, ContentBlock, CoreError, LlmRuntimeApi,
    MessageContent, PreparedCall, Role, SystemBlock,
};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

#[path = "support/loop_services.rs"]
mod loop_services;
use loop_services::{
    TestModel, final_answer, model_context, prepared, reply, tool_then_final_model,
};

fn input() -> LoopInput {
    LoopInput {
        is_mute: None,
        runtime_id: "rt".into(),
        session_id: "s".into(),
        agent_instance_id: "a".into(),
        submission_id: "sub".into(),
        run_id: "r".into(),
        agent_context: Default::default(),
        prompt: Prompt::text("hello"),
        cancellation: CancellationToken::new(),
        origin: InputOrigin::User,
        limits: LoopLimits::default(),
    }
}

/// 带给定限额的运行输入：限额随输入交给 Loop，对这一次 Run 生效。
fn limited(limits: LoopLimits) -> LoopInput {
    LoopInput { limits, ..input() }
}
fn observe_stages(
    ctx: &PluginRunContext,
) -> Arc<Mutex<Vec<(&'static str, LoopStageNotification)>>> {
    let notifications = Arc::new(Mutex::new(Vec::new()));
    let observed = notifications.clone();
    ctx.on(Listener::<LoopStageEvent>::sync(move |_, notice| {
        observed
            .lock()
            .unwrap()
            .push((LoopStageEvent::NAME, notice.properties));
        Ok(())
    }))
    .unwrap();
    notifications
}

/// 每轮只结算一次，先发布 TurnEnd 再进入下一轮；有工具调用时引擎默认继续。
#[tokio::test]
async fn turns_finalize_once_and_continue_after_turn_end() {
    let (_runtime, plugin_ctx) = model_context(loop_services::tool_then_final_model()).await;
    let notifications = observe_stages(&plugin_ctx);
    let factory = DefaultLoopFactory::default().with_plugin_ctx(plugin_ctx);
    let report = factory.create(input()).unwrap().run().await;
    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert_eq!(report.turns.len(), 2);
    assert_ne!(report.turns[0].turn_id, report.turns[1].turn_id);
    assert!(
        report
            .turns
            .iter()
            .all(|t| t.finalize_complete && t.succeeded)
    );
    // 有工具调用的第 1 轮不询问扩展；模型给出最终答复的第 2 轮询问一次，没有监听器要求继续。
    assert_eq!(report.continuation_history.len(), 1);
    assert!(!report.continuation_history[0].is_continue);
    assert!(!report.continuation_history[0].started_next_turn);
    let notices = notifications.lock().unwrap();
    let tool_phase_starts: Vec<_> = notices
        .iter()
        .filter(|notice| notice.1.stage == LoopStage::Before(Phase::ToolExecution))
        .map(|notice| notice.1.turn_id.clone().unwrap())
        .collect();
    assert_eq!(tool_phase_starts, [report.turns[0].turn_id.clone()]);
    assert!(report.turns[1].phases.iter().any(|phase| {
        phase.phase == Phase::ToolExecution && phase.result == PhaseResult::NotExecuted
    }));
    assert_eq!(notices.first().unwrap().1.stage, LoopStage::LoopStart);
    assert_eq!(
        notices.last().unwrap().1.stage,
        LoopStage::LoopEnd {
            outcome: LoopOutcome::Completed,
            stop_reason: None,
            turn_count: 2,
        }
    );
    assert_eq!(notices.first().unwrap().1.turn_id, None);
    assert_eq!(notices.last().unwrap().1.turn_id, None);
    // 每条阶段通知都来自带 agent-runtime 前缀的阶段事件。
    assert!(
        notices
            .iter()
            .all(|notice| notice.0 == LoopStageEvent::NAME)
    );
    let turn_ids: Vec<_> = notices
        .iter()
        .filter(|notice| notice.1.stage == LoopStage::TurnEnd)
        .map(|notice| notice.1.turn_id.clone().unwrap())
        .collect();
    assert_eq!(
        turn_ids,
        [
            report.turns[0].turn_id.clone(),
            report.turns[1].turn_id.clone()
        ]
    );
    assert!(
        notices
            .iter()
            .all(|notice| notice.1.session_id == report.session_id
                && notice.1.run_id == report.run_id)
    );
    assert_eq!(LoopStageEvent::NAME, "agent-runtime/loop.stage");
    assert_eq!(LoopLifecycleWaterfall::NAME, "agent-runtime/loop.lifecycle");
    assert_eq!(LoopPhaseWaterfall::NAME, "agent-runtime/loop.phase");
    assert_eq!(
        LoopContinuationWaterfall::NAME,
        "agent-runtime/loop.continuation"
    );
}

/// 模型每轮都要求调用工具时，轮数上限应阻止启动下一轮。
#[tokio::test]
async fn max_turns_blocks_requested_continuation() {
    let (_runtime, plugin_ctx) = model_context(loop_services::always_tool_model()).await;
    let handle = DefaultLoopFactory::default()
        .with_plugin_ctx(plugin_ctx)
        .create(limited(LoopLimits {
            max_turns: Some(1),
            ..Default::default()
        }))
        .unwrap();
    let r = handle.run().await;
    assert_eq!(r.outcome, LoopOutcome::Stopped);
    assert_eq!(r.stop_reason, Some(StopReason::MaxTurns));
    assert_eq!(r.turns.len(), 1);
    assert!(r.continuation_history.is_empty());
}

fn failure() -> impl LlmRuntimeApi {
    TestModel(|_| {
        Ok(prepared(|_| {
            futures_util::stream::iter([Chunk::Finish(Err(ErrorCategory::Internal.into()))]).boxed()
        }))
    })
}

use futures_util::StreamExt;

/// 模型失败后仍调用后置钩子、Finalize 和 TurnEnd。
#[tokio::test]
async fn failed_model_runs_after_finalize_and_turn_end() {
    let (_runtime, plugin_ctx) = model_context(failure()).await;
    let notifications = observe_stages(&plugin_ctx);
    let handle = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .create(input())
        .unwrap();
    let r = handle.run().await;
    assert_eq!(r.outcome, LoopOutcome::Failed);
    assert!(r.turns[0].model_submitted && r.turns[0].finalize_complete);
    let notices = notifications.lock().unwrap();
    assert!(notices.iter().any(|notice| matches!(
        notice.1.stage,
        LoopStage::After {
            phase: Phase::ModelRequest,
            result: PhaseResult::Failed,
            error: Some(LoopErrorReason::HandlerFailed),
            ..
        }
    )));
    assert!(
        notices
            .iter()
            .any(|notice| notice.1.stage == LoopStage::TurnEnd)
    );
    assert!(notices.iter().any(|notice| matches!(
        notice.1.stage,
        LoopStage::After {
            phase: Phase::ToolExecution,
            result: PhaseResult::NotExecuted,
            skipped: Some(SkipReason::PriorError(_)),
            ..
        }
    )));
    assert!(
        !notices
            .iter()
            .any(|notice| notice.1.stage == LoopStage::Before(Phase::ToolExecution))
    );
}
fn waiting_model(started: Arc<tokio::sync::Notify>) -> impl LlmRuntimeApi {
    TestModel(move |_| {
        let started = started.clone();
        Ok(prepared(move |call| {
            futures_util::stream::once(async move {
                started.notify_one();
                call.signal.cancelled().await;
                Chunk::Finish(Err(ErrorCategory::Cancelled.into()))
            })
            .boxed()
        }))
    })
}
/// 中断活动模型请求后结算当前轮，并拒绝重复执行已结算的句柄。
#[tokio::test]
async fn abort_finalizes_the_turn_and_seals_the_handle() {
    let started = Arc::new(tokio::sync::Notify::new());
    let (_runtime, plugin_ctx) = model_context(waiting_model(started.clone())).await;
    let handle = Arc::new(
        LoopEngine::new()
            .with_plugin_ctx(plugin_ctx)
            .create(input())
            .unwrap(),
    );
    let running = handle.clone();
    let task = tokio::spawn(async move { running.run().await });
    started.notified().await;
    assert_eq!(handle.snapshot().turn_count, 1);
    assert_eq!(handle.abort(), AbortResult::Accepted);
    assert_eq!(handle.abort(), AbortResult::AlreadyStopping);
    assert_eq!(handle.status(), LoopStatus::Interrupting);
    let report = tokio::time::timeout(std::time::Duration::from_secs(3), task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(report.outcome, LoopOutcome::Interrupted);
    assert!(report.turns[0].finalize_complete);
    assert!(report.continuation_history.is_empty());
    assert!(report.cleanup.completed && report.cleanup.safe_to_release);
    assert!(report.cleanup.errors.is_empty());
    assert_eq!(handle.snapshot().status, LoopStatus::Idle);
    assert_eq!(handle.abort(), AbortResult::AlreadyCompleted);
    let repeated = handle.run().await;
    assert_eq!(repeated.outcome, LoopOutcome::Failed);
    assert_eq!(
        repeated.errors[0].reason,
        LoopErrorReason::HandleAlreadyStarted
    );
}

/// 把阶段事件按发出顺序记到同一个列表，用来比较阶段事件的先后。
fn observe_loop_events(ctx: &PluginRunContext) -> Arc<Mutex<Vec<String>>> {
    let events = Arc::new(Mutex::new(Vec::new()));
    let stages = events.clone();
    ctx.on(Listener::<LoopStageEvent>::sync(move |_, notice| {
        let label = match notice.properties.stage {
            LoopStage::LoopStart => "loop start",
            LoopStage::LoopEnd { .. } => "loop end",
            _ => "other stage",
        };
        stages.lock().unwrap().push(label.to_owned());
        Ok(())
    }))
    .unwrap();
    events
}

/// 正常运行前后句柄状态都是 Idle；运行前和结束后的中止、结束后的重复运行都被拒绝。
#[tokio::test]
async fn completed_run_starts_and_ends_idle() {
    let (_runtime, plugin_ctx) = model_context(loop_services::final_answer_model()).await;
    let events = observe_loop_events(&plugin_ctx);
    let handle = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .create(input())
        .unwrap();
    // 还没有运行时中止被拒绝，状态不变。
    assert_eq!(handle.abort(), AbortResult::Rejected);
    assert_eq!(handle.status(), LoopStatus::Idle);

    let report = handle.run().await;
    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert_eq!(handle.status(), LoopStatus::Idle);
    // LoopStart 是第一个阶段事件，LoopEnd 是最后一个。
    {
        let events = events.lock().unwrap();
        assert_eq!(events.first().unwrap(), "loop start");
        assert_eq!(events.last().unwrap(), "loop end");
    }

    // 运行结束后重复运行、重复中止都被拒绝，状态不变。
    let repeated = handle.run().await;
    assert_eq!(repeated.outcome, LoopOutcome::Failed);
    assert_eq!(handle.abort(), AbortResult::AlreadyCompleted);
    assert_eq!(handle.status(), LoopStatus::Idle);
}

/// 中止被接受后句柄状态为 Interrupting，结束后回到 Idle；重复中止返回 AlreadyStopping。
#[tokio::test]
async fn aborted_run_records_interrupting_then_idle() {
    let started = Arc::new(tokio::sync::Notify::new());
    let (_runtime, plugin_ctx) = model_context(waiting_model(started.clone())).await;
    let events = observe_loop_events(&plugin_ctx);
    let handle = Arc::new(
        LoopEngine::new()
            .with_plugin_ctx(plugin_ctx)
            .create(input())
            .unwrap(),
    );
    let running = handle.clone();
    let task = tokio::spawn(async move { running.run().await });
    started.notified().await;
    assert_eq!(handle.abort(), AbortResult::Accepted);
    // 中止返回之前状态已改为 Interrupting；再次中止不改变它。
    assert_eq!(handle.status(), LoopStatus::Interrupting);
    assert_eq!(handle.abort(), AbortResult::AlreadyStopping);
    assert_eq!(handle.status(), LoopStatus::Interrupting);

    let report = tokio::time::timeout(std::time::Duration::from_secs(3), task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(report.outcome, LoopOutcome::Interrupted);
    assert_eq!(handle.status(), LoopStatus::Idle);
    // LoopEnd 仍是最后一个阶段事件。
    assert_eq!(events.lock().unwrap().last().unwrap(), "loop end");
}

fn measured_model() -> impl LlmRuntimeApi {
    TestModel(|_| {
        Ok(prepared(|_| {
            futures_util::stream::iter([reply(Vec::new(), 3)]).boxed()
        }))
    })
}

/// 模型请求失败且带已知用量；每次请求都失败。
fn failure_with_usage() -> impl LlmRuntimeApi {
    TestModel(|_| {
        Ok(prepared(|_| {
            let error = ModelFailure::from(core_contracts::ErrorCategory::Internal)
                .with_usage(Some(inference::ModelUsage::default()));
            futures_util::stream::iter([Chunk::Finish(Err(error.into()))]).boxed()
        }))
    })
}

/// 记录续推 waterfall 被调用的次数。
fn count_continuations(plugin_ctx: &PluginRunContext) -> Arc<AtomicUsize> {
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = calls.clone();
    plugin_ctx
        .on::<LoopContinuationWaterfall>(Listener::around(
            move |_, input: LoopContinuationInput, next| {
                let observed = observed.clone();
                Box::pin(async move {
                    observed.fetch_add(1, Ordering::SeqCst);
                    next.run(input).await
                })
            },
        ))
        .unwrap();
    calls
}

/// 登记一个监听器：只要本轮出错就要求重试；模型正常结束的轮次不要求继续。
fn retry_every_error(plugin_ctx: &PluginRunContext) {
    plugin_ctx
        .on::<LoopContinuationWaterfall>(Listener::around(
            |_, input: LoopContinuationInput, next| {
                Box::pin(async move {
                    if input.error.is_some() {
                        Ok(Continuation {
                            is_continue: true,
                            source: "test".into(),
                            reason: "retry".into(),
                            input: None,
                        })
                    } else {
                        next.run(input).await
                    }
                })
            },
        ))
        .unwrap();
}

/// 登记一个监听器：只在第 1 次询问时要求继续，之后的询问交给后续监听器。
fn continue_on_first_ask(plugin_ctx: &PluginRunContext) {
    plugin_ctx
        .on::<LoopContinuationWaterfall>(Listener::around(
            |_, input: LoopContinuationInput, next| {
                Box::pin(async move {
                    if input.turn_count == 1 {
                        Ok(Continuation {
                            is_continue: true,
                            source: "test".into(),
                            reason: "retry".into(),
                            input: None,
                        })
                    } else {
                        next.run(input).await
                    }
                })
            },
        ))
        .unwrap();
}

/// 登记一个监听器：核对每次询问都发生在结算之后；之后的决定由后续监听器给出。
fn retry_first_error(plugin_ctx: &PluginRunContext) {
    plugin_ctx
        .on::<LoopContinuationWaterfall>(Listener::around(
            |_, input: LoopContinuationInput, next| {
                Box::pin(async move {
                    assert!(input.turn.finalize_complete);
                    next.run(input).await
                })
            },
        ))
        .unwrap();
    continue_on_first_ask(plugin_ctx);
}

/// 达到 token 上限时保留模型提交和用量。
#[tokio::test]
async fn token_limit_retains_work_already_submitted() {
    let (_runtime, plugin_ctx) = model_context(measured_model()).await;
    let handle = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .create(limited(LoopLimits {
            max_tokens: Some(3),
            ..Default::default()
        }))
        .unwrap();
    let r = handle.run().await;
    assert_eq!(r.outcome, LoopOutcome::Stopped);
    assert_eq!(r.stop_reason, Some(StopReason::MaxTokens));
    assert_eq!(r.turns.len(), 1);
    assert_eq!(r.usage.model_requests, 1);
    assert_eq!(r.usage.prompt_tokens, 3);
}

/// 扩展要求重试，但续推次数已用完时不再开启下一轮。
#[tokio::test]
async fn continuation_limit_blocks_a_requested_retry() {
    let (_runtime, plugin_ctx) = model_context(failure_with_usage()).await;
    retry_first_error(&plugin_ctx);
    let handle = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .create(limited(LoopLimits {
            max_continuations: Some(0),
            ..Default::default()
        }))
        .unwrap();
    let r = handle.run().await;
    assert_eq!(r.outcome, LoopOutcome::Stopped);
    assert_eq!(r.stop_reason, Some(StopReason::MaxContinuations));
    assert_eq!(r.turns.len(), 1);
    assert_eq!(r.continuation_history.len(), 1);
    assert!(r.continuation_history[0].is_continue);
    assert!(!r.continuation_history[0].started_next_turn);
}
/// 模型请求出错后，扩展要求重试，重试的那一轮成功。
#[tokio::test]
async fn context_limit_can_recover_with_known_usage() {
    let model = TestModel({
        let failed = AtomicUsize::new(0);
        move |_| {
            // 第 1 次请求上下文超限，之后给出最终答复。
            let first = failed.fetch_add(1, Ordering::SeqCst) == 0;
            Ok(prepared(move |_| {
                let chunks = if first {
                    let error =
                        ModelFailure::from_detail(ModelFailureDetail::ContextWindowExceeded)
                            .with_usage(Some(inference::ModelUsage::default()));
                    vec![Chunk::Finish(Err(error.into()))]
                } else {
                    vec![final_answer()]
                };
                futures_util::stream::iter(chunks).boxed()
            }))
        }
    });
    let (_runtime, plugin_ctx) = model_context(model).await;
    let calls = count_continuations(&plugin_ctx);
    retry_first_error(&plugin_ctx);
    let handle = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .create(input())
        .unwrap();
    let r = handle.run().await;
    assert_eq!(r.outcome, LoopOutcome::Completed);
    assert_eq!(r.usage.model_requests, 2);
    assert_eq!(r.turns.len(), 2);
    // 出错的轮次记录为不成功，重试的轮次记录为成功。
    assert!(!r.turns[0].succeeded && r.turns[1].succeeded);
    assert!(r.turns[0].model_submitted);
    assert_eq!(
        r.turns[0].phases[2].skipped,
        Some(SkipReason::PriorError(
            LoopErrorReason::ContextLimitExceeded
        ))
    );
    assert!(r.turns[0].errors[0].retryable && r.turns[0].finalize_complete);
    // 出错的那一轮询问一次；重试的那一轮正常结束，又询问一次。
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    // 每次询问都写一条续推记录。
    assert_eq!(r.continuation_history.len(), 2);
    assert!(r.continuation_history[0].is_continue && r.continuation_history[0].started_next_turn);
    assert!(!r.continuation_history[1].is_continue);
}

/// 模型请求出错且没有报告用量：重试与否交给扩展决定；扩展不要求继续时失败。
#[tokio::test]
async fn failed_request_without_usage_fails_the_run() {
    let (_runtime, plugin_ctx) = model_context(failure()).await;
    let calls = count_continuations(&plugin_ctx);
    let handle = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .create(input())
        .unwrap();
    let r = handle.run().await;
    assert_eq!(r.outcome, LoopOutcome::Failed);
    assert_eq!(r.stop_reason, None);
    assert_eq!(r.usage.model_requests, 1);
    assert!(r.turns[0].finalize_complete);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

/// 模型流没有任何结果就结束：记为出错，不能当成最终答复。
///
/// 这种请求没有报告用量，但错误已经明确；是否重试仍由扩展决定。
#[tokio::test]
async fn stream_without_result_is_an_error_not_a_final_answer() {
    let model = TestModel(|_| Ok(prepared(|_| futures_util::stream::empty().boxed())));
    let (_runtime, plugin_ctx) = model_context(model).await;
    let calls = count_continuations(&plugin_ctx);
    let handle = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .create(input())
        .unwrap();
    let r = handle.run().await;
    assert_eq!(r.outcome, LoopOutcome::Failed);
    assert_eq!(r.stop_reason, None);
    assert_eq!(r.turns.len(), 1);
    assert!(!r.turns[0].succeeded);
    assert_eq!(r.turns[0].errors[0].reason, LoopErrorReason::HandlerFailed);
    assert_eq!(r.turns[0].stop_reason, None);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}
/// 同一个错误连续出现：扩展每次都可以要求续推，引擎不再按错误原因限制次数。
#[tokio::test]
async fn the_same_error_can_be_retried_again() {
    // 前两次请求都以同一个原因失败，第三次给出最终答复。
    let model = TestModel({
        let requests = AtomicUsize::new(0);
        move |_| {
            let nth = requests.fetch_add(1, Ordering::SeqCst) + 1;
            Ok(prepared(move |_| {
                let chunks = if nth <= 2 {
                    let error = ModelFailure::from(core_contracts::ErrorCategory::Internal)
                        .with_usage(Some(inference::ModelUsage::default()));
                    vec![Chunk::Finish(Err(error.into()))]
                } else {
                    vec![final_answer()]
                };
                futures_util::stream::iter(chunks).boxed()
            }))
        }
    });
    let (_runtime, plugin_ctx) = model_context(model).await;
    let calls = count_continuations(&plugin_ctx);
    retry_every_error(&plugin_ctx);
    let handle = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .create(input())
        .unwrap();
    let r = handle.run().await;
    assert_eq!(r.outcome, LoopOutcome::Completed);
    assert_eq!(r.turns.len(), 3);
    // 前两轮出错时各询问一次，第三轮正常结束再询问一次。
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    assert_eq!(r.continuation_history.len(), 3);
    // 同一个错误照样续推了两次，两次都实际进入了下一轮。
    assert_eq!(r.turns[0].errors[0].reason, r.turns[1].errors[0].reason);
    assert!(r.continuation_history[0].is_continue && r.continuation_history[0].started_next_turn);
    assert!(r.continuation_history[1].is_continue && r.continuation_history[1].started_next_turn);
    assert!(!r.continuation_history[2].is_continue);
}

/// 同一错误可以连续重试，只有续推次数预算能让它停下。
#[tokio::test]
async fn the_continuation_limit_stops_repeated_retries() {
    let (_runtime, plugin_ctx) = model_context(failure_with_usage()).await;
    let calls = count_continuations(&plugin_ctx);
    retry_every_error(&plugin_ctx);
    let handle = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .create(limited(LoopLimits {
            max_continuations: Some(1),
            ..Default::default()
        }))
        .unwrap();
    let r = handle.run().await;
    assert_eq!(r.outcome, LoopOutcome::Stopped);
    assert_eq!(r.stop_reason, Some(StopReason::MaxContinuations));
    assert_eq!(r.turns.len(), 2);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(r.continuation_history.len(), 2);
    assert!(
        r.continuation_history
            .iter()
            .all(|record| record.is_continue)
    );
    assert!(r.continuation_history[0].started_next_turn);
    assert!(!r.continuation_history[1].started_next_turn);
}

/// 结算钩子失败后，扩展要求重试且重试成功：运行完成。
#[tokio::test]
async fn finalize_error_can_be_retried() {
    // 第 1 轮的结算钩子失败，之后不再失败。
    #[derive(Default)]
    struct FailOnce(AtomicUsize);
    impl LoopExtension for FailOnce {
        fn finalize<'a>(&'a self, _: &'a mut LoopContext) -> HookFuture<'a, ()> {
            Box::pin(async move {
                if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
                    Err("finalize failed once".into())
                } else {
                    Ok(())
                }
            })
        }
    }
    let (_runtime, plugin_ctx) = model_context(loop_services::final_answer_model()).await;
    let calls = count_continuations(&plugin_ctx);
    continue_on_first_ask(&plugin_ctx);
    let handle = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .with_extension(Arc::new(FailOnce::default()))
        .create(input())
        .unwrap();
    let r = handle.run().await;
    assert_eq!(r.outcome, LoopOutcome::Completed);
    assert_eq!(r.turns.len(), 2);
    // 出错的那一轮询问一次；重试的那一轮正常结束，又询问一次。
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(r.continuation_history.len(), 2);
    assert!(r.continuation_history[0].is_continue && r.continuation_history[0].started_next_turn);
    assert!(!r.continuation_history[1].is_continue);
    // 出错的轮次结算不完整，重试的那一轮结算完整并成功。
    assert!(!r.turns[0].succeeded && !r.turns[0].finalize_complete);
    assert!(r.turns[1].succeeded && r.turns[1].finalize_complete);
}

struct BrokenHooks;
impl LoopExtension for BrokenHooks {
    fn after<'a>(
        &'a self,
        phase: Phase,
        _: PhaseResult,
        _: &'a mut LoopContext,
    ) -> HookFuture<'a, ()> {
        Box::pin(async move {
            if phase == Phase::ModelRequest {
                Err("after error".into())
            } else {
                Ok(())
            }
        })
    }
    fn finalize<'a>(&'a self, _: &'a mut LoopContext) -> HookFuture<'a, ()> {
        Box::pin(async { Err("finalize error".into()) })
    }
}
/// 处理器及多个扩展同时失败时应按实际发生顺序保留错误。
#[tokio::test]
async fn handler_after_and_finalize_errors_are_retained_in_order() {
    let (_runtime, plugin_ctx) = model_context(failure()).await;
    let handle = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .with_extension(Arc::new(BrokenHooks))
        .with_extension(Arc::new(BrokenHooks))
        .create(input())
        .unwrap();
    let r = handle.run().await;
    assert_eq!(r.outcome, LoopOutcome::Failed);
    assert!(!r.turns[0].finalize_complete);
    assert_eq!(
        r.errors.iter().map(|e| e.reason).collect::<Vec<_>>(),
        [
            LoopErrorReason::HandlerFailed,
            LoopErrorReason::AfterHook,
            LoopErrorReason::AfterHook,
            LoopErrorReason::FinalizeIncomplete,
            LoopErrorReason::FinalizeIncomplete
        ]
    );
    // 即便没有续推监听器要求继续，引擎也会向扩展询问一次并记录默认不继续。
    assert_eq!(r.continuation_history.len(), 1);
    assert!(!r.continuation_history[0].is_continue);
}

/// 前置链失败后不提交模型，后置链仍收到本阶段结果。
#[tokio::test]
async fn phase_waterfall_before_error_blocks_handler_and_after_still_runs() {
    #[derive(Default)]
    struct ReadExtras(Mutex<Vec<(String, String)>>);
    impl LoopExtension for ReadExtras {
        fn finalize<'a>(&'a self, ctx: &'a mut LoopContext) -> HookFuture<'a, ()> {
            let mut seen = self.0.lock().unwrap();
            seen.extend(
                ctx.payload
                    .extras
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone())),
            );
            Box::pin(async { Ok(()) })
        }
    }
    let ext = Arc::new(ReadExtras::default());
    let forbidden = TestModel(|_| -> Result<inference::PreparedCall, CoreError> {
        unreachable!("handler must not run after the Before waterfall failed")
    });
    let (_runtime, plugin_ctx) = model_context(forbidden).await;
    plugin_ctx
        .on::<LoopPhaseWaterfall>(Listener::around(|_, mut args: LoopPhaseHook, next| {
            Box::pin(async move {
                if args.phase == Phase::ModelRequest && args.result.is_none() {
                    return Err(CallbackError::new("waterfall rejected"));
                }
                if let Some(result) = args.result {
                    args.payload
                        .extras
                        .insert(format!("after:{:?}", args.phase), format!("{result:?}"));
                }
                next.run(args).await
            })
        }))
        .unwrap();
    let handle = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .with_extension(ext.clone())
        .create(input())
        .unwrap();
    let r = handle.run().await;
    assert_eq!(r.outcome, LoopOutcome::Failed);
    assert_eq!(r.errors[0].reason, LoopErrorReason::BeforeHook);
    assert_eq!(r.errors[0].phase, ErrorPhase::ModelRequest);
    assert_eq!(r.turns[0].phases[1].result, PhaseResult::NotExecuted);
    assert!(r.turns[0].phases[2].skipped.is_some());
    // After 写入的数据留在同一份 LoopContext 中，后续钩子可以读到。
    let seen = ext.0.lock().unwrap();
    assert!(seen.contains(&("after:ModelRequest".to_owned(), "NotExecuted".to_owned())));
    // 被前置错误整体跳过的阶段不进入 Phase 协议，接入点不会收到它的调用。
    assert!(!seen.iter().any(|(key, _)| key == "after:ToolExecution"));
}

/// 在阶段 waterfall 中挂起时受理中断：不执行后续阶段，也不进入下一轮。
#[tokio::test]
async fn accepted_abort_blocks_continuation_that_is_already_pending() {
    let (_runtime, plugin_ctx) = model_context(tool_then_final_model()).await;
    let started = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let (listener_started, listener_release) = (started.clone(), release.clone());
    // 模型请求阶段的后置 waterfall 先挂起，等中断被受理后再放行。
    plugin_ctx
        .on::<LoopPhaseWaterfall>(Listener::around(move |_, args: LoopPhaseHook, next| {
            let (started, release) = (listener_started.clone(), listener_release.clone());
            Box::pin(async move {
                if args.phase == Phase::ModelRequest && args.result.is_some() {
                    started.notify_one();
                    release.notified().await;
                }
                next.run(args).await
            })
        }))
        .unwrap();
    let handle = Arc::new(
        LoopEngine::new()
            .with_plugin_ctx(plugin_ctx)
            .create(input())
            .unwrap(),
    );
    let run = handle.clone();
    let task = tokio::spawn(async move { run.run().await });
    tokio::time::timeout(std::time::Duration::from_secs(2), started.notified())
        .await
        .unwrap();
    assert_eq!(handle.abort(), AbortResult::Accepted);
    release.notify_one();
    let r = task.await.unwrap();
    assert_eq!(r.outcome, LoopOutcome::Interrupted);
    assert_eq!(r.turns.len(), 1);
    // 中断之后工具执行阶段不再执行，也不会开启下一轮。
    assert_eq!(
        r.turns[0].phases[2].skipped,
        Some(SkipReason::Cancelled),
        "{:?}",
        r.turns[0].phases
    );
    assert!(r.continuation_history.is_empty());
}
/// 模型请求先出错，续推 waterfall 自己再出错：结果为失败，两种错误都保留在报告中。
#[tokio::test]
async fn continuation_waterfall_error_fails_the_run_after_finalize() {
    // 模型请求要带着已知的用量失败，否则引擎不会询问扩展。
    let (_runtime, plugin_ctx) = model_context(failure_with_usage()).await;
    plugin_ctx
        .on::<LoopContinuationWaterfall>(Listener::around(|_, _, _| {
            Box::pin(async { Err(CallbackError::new("continuation failed")) })
        }))
        .unwrap();
    let report = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .create(input())
        .unwrap()
        .run()
        .await;
    assert_eq!(report.outcome, LoopOutcome::Failed);
    assert_eq!(report.turns.len(), 1);
    assert!(report.turns[0].finalize_complete);
    assert_eq!(
        report
            .errors
            .iter()
            .map(|error| error.phase)
            .collect::<Vec<_>>(),
        [ErrorPhase::ModelRequest, ErrorPhase::Continuation]
    );
    assert_eq!(report.errors[1].reason, LoopErrorReason::ContinuationFailed);
    // 续推 waterfall 出错时没有形成任何决定，所以没有续推记录。
    assert!(report.continuation_history.is_empty());
}

#[derive(Default)]
struct WaitingFinalize {
    started: tokio::sync::Notify,
}
impl LoopExtension for WaitingFinalize {
    fn finalize<'a>(&'a self, ctx: &'a mut LoopContext) -> HookFuture<'a, ()> {
        Box::pin(async move {
            self.started.notify_one();
            ctx.cancelled().await;
            Ok(())
        })
    }
}
/// 在 Finalize 等待期间受理显式取消，报告为 Interrupted。
#[tokio::test]
async fn late_abort_in_finalize_returns_interrupted() {
    let (_runtime, plugin_ctx) = model_context(loop_services::final_answer_model()).await;
    let listener = Arc::new(WaitingFinalize::default());
    let handle = Arc::new(
        DefaultLoopFactory::default()
            .with_plugin_ctx(plugin_ctx)
            .with_extension(listener.clone())
            .create(input())
            .unwrap(),
    );
    let run = handle.clone();
    let task = tokio::spawn(async move { run.run().await });
    listener.started.notified().await;
    assert_eq!(handle.abort(), AbortResult::Accepted);
    let report = tokio::time::timeout(std::time::Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(report.outcome, LoopOutcome::Interrupted);
    assert!(report.turns[0].finalize_complete);
    assert_eq!(handle.status(), LoopStatus::Idle);
}

struct ObserveSettled;
impl LoopExtension for ObserveSettled {
    fn turn_end<'a>(&'a self, ctx: &'a mut LoopContext) -> HookFuture<'a, ()> {
        // 轮次是否成功在结算时才填写；轮次结束时它还没有出错，也没有被中断。
        assert!(!ctx.current_turn().finalize_complete && !ctx.is_cancelled());
        assert!(ctx.current_turn().errors.is_empty());
        Box::pin(async { Ok(()) })
    }
}

/// 通知监听器失败时，Turn 仍应完成结算。
#[tokio::test]
async fn turn_end_notification_failure_does_not_fail_the_run() {
    let (_runtime, ctx) = model_context(loop_services::final_answer_model()).await;
    let notifications = observe_stages(&ctx);
    ctx.on(Listener::<LoopStageEvent>::sync(|_, notice| {
        if notice.properties.stage == LoopStage::TurnEnd {
            return Err(CallbackError::new("observer failed"));
        }
        Ok(())
    }))
    .unwrap();
    let report = DefaultLoopFactory::default()
        .with_plugin_ctx(ctx)
        .with_extension(Arc::new(ObserveSettled))
        .create(input())
        .unwrap()
        .run()
        .await;
    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert!(report.turns[0].succeeded && report.turns[0].finalize_complete);
    assert!(report.errors.is_empty());
    let notices = notifications.lock().unwrap();
    assert!(notices.iter().any(|notice| matches!(
        notice.1.stage,
        LoopStage::Finalized {
            finalize_complete: true,
            succeeded: true,
            ..
        }
    )));
}

#[derive(Clone)]
struct RecordingAssembly(Arc<Mutex<Vec<PromptPart>>>);

impl LoopExtension for RecordingAssembly {
    fn before<'a>(&'a self, phase: Phase, ctx: &'a mut LoopContext) -> HookFuture<'a, ()> {
        Box::pin(async move {
            if phase == Phase::ContextAssembly {
                *self.0.lock().unwrap() = ctx.prompt().parts.clone();
            }
            Ok(())
        })
    }
}

/// Runtime 把整份 Prompt 交给 Loop，结构化片段在上下文装配阶段仍可见。
#[tokio::test]
async fn runtime_passes_prompt_parts_to_context_assembly() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut loop_input = input();
    loop_input.prompt.parts = vec![
        PromptPart::Text {
            text: "hello".into(),
        },
        PromptPart::File {
            id: None,
            media_type: "image/png".into(),
            filename: None,
            url: "file:///image.png".into(),
            source: None,
        },
    ];
    let (_runtime, plugin_ctx) = model_context(loop_services::final_answer_model()).await;
    let report = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .with_extension(Arc::new(RecordingAssembly(seen.clone())))
        .create(loop_input)
        .unwrap()
        .run()
        .await;
    assert_eq!(report.outcome, LoopOutcome::Completed);
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    assert!(matches!(&seen[1], PromptPart::File { .. }));
}

/// 登记一个监听器：模型请求阶段执行完毕后，在数据上设置停止信号。
///
/// 阶段信息要在把参数交给后续监听器之前读出来，之后参数就不归本监听器所有了。
fn stop_after_model_request(
    plugin_ctx: &PluginRunContext,
    stop_reason: StopReason,
    source: &'static str,
) {
    plugin_ctx
        .on::<LoopPhaseWaterfall>(Listener::around(move |_, mut args: LoopPhaseHook, next| {
            let after_model = args.phase == Phase::ModelRequest && args.result.is_some();
            let stop_reason = stop_reason.clone();
            Box::pin(async move {
                if after_model {
                    args.payload.stop_signal = Some(StopSignal {
                        stop_reason,
                        source: source.into(),
                    });
                }
                next.run(args).await
            })
        }))
        .unwrap();
}

/// 出错的轮次同时被监听器叫停：结果为已停止，不询问扩展是否重试。
#[tokio::test]
async fn extension_stop_wins_over_an_error() {
    let (_runtime, plugin_ctx) = model_context(failure_with_usage()).await;
    let calls = count_continuations(&plugin_ctx);
    stop_after_model_request(
        &plugin_ctx,
        StopReason::Requested("budget-guard".into()),
        "budget-guard",
    );
    let handle = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .create(input())
        .unwrap();
    let r = handle.run().await;
    assert_eq!(r.outcome, LoopOutcome::Stopped);
    assert_eq!(
        r.stop_reason,
        Some(StopReason::Requested("budget-guard".into()))
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(r.turns.len(), 1);
    // 错误仍然保留在这一轮的记录里，只是运行结果按监听器要求的停止给出。
    assert_eq!(r.turns[0].errors[0].reason, LoopErrorReason::HandlerFailed);
    assert_eq!(
        r.turns[0].stop_reason,
        Some(StopReason::Requested("budget-guard".into()))
    );
}

/// 停止信号先于同一轮里后来的 waterfall 错误登记，所以扩展叫停决定运行结果。
///
/// 监听器在同一个 waterfall 里既设置停止信号又返回错误时，信号到不了引擎：
/// waterfall 出错时，宿主丢弃监听器改过的数据，只把错误交给引擎。
/// 这里把两件事放在同一次运行的两个 waterfall 里，验证引擎按登记的先后取结果。
#[tokio::test]
async fn a_later_waterfall_error_does_not_override_an_extension_stop() {
    let (_runtime, plugin_ctx) = model_context(loop_services::final_answer_model()).await;
    stop_after_model_request(&plugin_ctx, StopReason::Requested("guard".into()), "guard");
    // 引擎读取停止信号之后，本轮剩余的阶段都会跳过；让这一轮结束后的 waterfall 出错。
    plugin_ctx
        .on::<LoopLifecycleWaterfall>(Listener::around(|_, args: LoopLifecycleHook, _next| {
            Box::pin(async move {
                if args.stage == LoopLifecycleStage::AfterTurnEnd {
                    Err(CallbackError::new("turn end rejected"))
                } else {
                    Ok(args.payload)
                }
            })
        }))
        .unwrap();
    let report = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .create(input())
        .unwrap()
        .run()
        .await;
    assert_eq!(report.outcome, LoopOutcome::Stopped);
    assert_eq!(
        report.stop_reason,
        Some(StopReason::Requested("guard".into()))
    );
    assert!(
        report
            .errors
            .iter()
            .any(|error| error.reason == LoopErrorReason::AfterHook)
    );
}

/// 中断发生在每轮结束后的 waterfall 中：结果为被中断，不会开启下一轮。
#[tokio::test]
async fn abort_during_after_turn_waterfall_interrupts() {
    let (_runtime, plugin_ctx) = model_context(tool_then_final_model()).await;
    let started = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let (listener_started, listener_release) = (started.clone(), release.clone());
    plugin_ctx
        .on::<LoopLifecycleWaterfall>(Listener::around(move |_, args: LoopLifecycleHook, next| {
            let (started, release) = (listener_started.clone(), listener_release.clone());
            Box::pin(async move {
                // 第 1 轮已经结算；在它结束后的 waterfall 里挂起，等中断被受理。
                // 轮次结束后的 waterfall 带有这一轮的标识，按它认出第 1 轮。
                let first_turn = args.turn_id == Some(TurnId::new("r/1"));
                if args.stage == LoopLifecycleStage::AfterTurnEnd && first_turn {
                    started.notify_one();
                    release.notified().await;
                }
                next.run(args).await
            })
        }))
        .unwrap();
    let handle = Arc::new(
        LoopEngine::new()
            .with_plugin_ctx(plugin_ctx)
            .create(input())
            .unwrap(),
    );
    let run = handle.clone();
    let task = tokio::spawn(async move { run.run().await });
    tokio::time::timeout(std::time::Duration::from_secs(2), started.notified())
        .await
        .unwrap();
    assert_eq!(handle.abort(), AbortResult::Accepted);
    release.notify_one();
    let r = task.await.unwrap();
    assert_eq!(r.outcome, LoopOutcome::Interrupted);
    assert_eq!(r.turns.len(), 1);
    assert!(r.continuation_history.is_empty());
}

/// 轮数上限为 0：不开启任何轮次，结果为已停止，原因为轮数用完。
#[tokio::test]
async fn max_turns_zero_opens_no_turn() {
    let (_runtime, plugin_ctx) = model_context(loop_services::final_answer_model()).await;
    let handle = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .create(limited(LoopLimits {
            max_turns: Some(0),
            ..Default::default()
        }))
        .unwrap();
    let r = handle.run().await;
    assert_eq!(r.outcome, LoopOutcome::Stopped);
    assert_eq!(r.stop_reason, Some(StopReason::MaxTurns));
    assert!(r.turns.is_empty());
    assert_eq!(r.usage.model_requests, 0);
}

/// 模型正常结束时也询问扩展；没有监听器要求继续时运行完成，并留下一条不继续的续推记录。
#[tokio::test]
async fn a_final_answer_asks_the_listeners_before_completing() {
    let (_runtime, plugin_ctx) = model_context(loop_services::final_answer_model()).await;
    let calls = count_continuations(&plugin_ctx);
    let handle = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .create(input())
        .unwrap();
    let r = handle.run().await;
    assert_eq!(r.outcome, LoopOutcome::Completed);
    assert_eq!(r.turns.len(), 1);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(r.continuation_history.len(), 1);
    assert!(!r.continuation_history[0].is_continue);
    assert!(!r.continuation_history[0].started_next_turn);
}

/// 模型正常结束的轮次被监听器叫停：结果为已停止，不询问扩展是否继续。
#[tokio::test]
async fn an_extension_stop_skips_the_continuation_ask() {
    let (_runtime, plugin_ctx) = model_context(loop_services::final_answer_model()).await;
    let calls = count_continuations(&plugin_ctx);
    stop_after_model_request(
        &plugin_ctx,
        StopReason::Requested("budget-guard".into()),
        "budget-guard",
    );
    let handle = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .create(input())
        .unwrap();
    let r = handle.run().await;
    assert_eq!(r.outcome, LoopOutcome::Stopped);
    assert_eq!(
        r.stop_reason,
        Some(StopReason::Requested("budget-guard".into()))
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(r.continuation_history.is_empty());
}

#[tokio::test]
async fn stop_signal_preserves_stop_reason_independently_of_source() {
    let (_runtime, plugin_ctx) = model_context(loop_services::final_answer_model()).await;
    stop_after_model_request(
        &plugin_ctx,
        StopReason::Requested("hook stop reason".into()),
        "ignored-source",
    );
    let handle = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .create(input())
        .unwrap();
    let report = handle.run().await;
    assert_eq!(report.outcome, LoopOutcome::Stopped);
    assert_eq!(
        report.stop_reason,
        Some(StopReason::Requested("hook stop reason".into()))
    );
}

/// 模型正常结束的轮次上监听器要求继续：开启下一轮；下一轮正常结束且不再被要求继续，运行完成。
#[tokio::test]
async fn a_requested_continuation_after_a_final_answer_opens_the_next_turn() {
    let (_runtime, plugin_ctx) = model_context(loop_services::final_answer_model()).await;
    continue_on_first_ask(&plugin_ctx);
    let r = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .create(input())
        .unwrap()
        .run()
        .await;
    assert_eq!(r.outcome, LoopOutcome::Completed);
    assert_eq!(r.turns.len(), 2);
    assert_eq!(r.continuation_history.len(), 2);
    assert!(r.continuation_history[0].is_continue && r.continuation_history[0].started_next_turn);
    assert!(!r.continuation_history[1].is_continue);
}

/// 模型正常结束的轮次上，续推 waterfall 执行期间受理中止：不开启下一轮，结果为被中断。
#[tokio::test]
async fn an_abort_during_the_continuation_ask_interrupts_the_run() {
    let (_runtime, plugin_ctx) = model_context(loop_services::final_answer_model()).await;
    let started = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let (listener_started, listener_release) = (started.clone(), release.clone());
    // 续推 waterfall 先挂起，等中止被受理后再放行。
    plugin_ctx
        .on::<LoopContinuationWaterfall>(Listener::around(
            move |_, input: LoopContinuationInput, next| {
                let (started, release) = (listener_started.clone(), listener_release.clone());
                Box::pin(async move {
                    started.notify_one();
                    release.notified().await;
                    next.run(input).await
                })
            },
        ))
        .unwrap();
    let handle = Arc::new(
        LoopEngine::new()
            .with_plugin_ctx(plugin_ctx)
            .create(input())
            .unwrap(),
    );
    let run = handle.clone();
    let task = tokio::spawn(async move { run.run().await });
    tokio::time::timeout(std::time::Duration::from_secs(2), started.notified())
        .await
        .unwrap();
    assert_eq!(handle.abort(), AbortResult::Accepted);
    release.notify_one();
    let r = task.await.unwrap();
    assert_eq!(r.outcome, LoopOutcome::Interrupted);
    assert_eq!(r.turns.len(), 1);
}

/// 上下文服务与会话服务都是必需依赖：没有宿主上下文时，运行在写入用户输入处失败，
/// 不开启轮次，也不发出模型请求。
#[tokio::test]
async fn a_run_without_a_host_context_fails_before_the_first_turn() {
    let handle = LoopEngine::new().create(input()).unwrap();
    let r = handle.run().await;
    assert_eq!(r.outcome, LoopOutcome::Failed);
    assert_eq!(r.turns.len(), 0);
    assert_eq!(r.usage.model_requests, 0);
    let error = &r.errors[0];
    assert_eq!(error.phase, ErrorPhase::LoopStart);
    assert_eq!(error.reason, LoopErrorReason::HandlerFailed);
}

/// LLM 请求前置 waterfall：订阅方可以在提交模型前改写本轮请求投影，模型必须收到改写结果。
#[tokio::test]
async fn llm_request_pre_waterfall_rewrites_the_prepared_request() {
    let model = TestModel(|_| -> Result<PreparedCall, CoreError> {
        Ok(prepared(|call: AdapterCall| {
            assert_eq!(
                call.system,
                vec![SystemBlock {
                    text: "overridden system".into(),
                    cache_control: None,
                }]
            );
            assert_eq!(
                call.messages,
                vec![AdapterMessage {
                    role: Role::User,
                    content: MessageContent::Text("overridden message".into()),
                }]
            );
            assert!(call.tools.is_empty());
            stream::iter(vec![reply(
                vec![ContentBlock::Text {
                    text: "ok".into(),
                    citations: None,
                    cache_control: None,
                }],
                1,
            )])
            .boxed()
        }))
    });
    let (_runtime, plugin_ctx) = model_context(model).await;
    plugin_ctx
        .on::<LoopLlmRequestPreWaterfall>(Listener::around(
            |_, mut args: LoopLlmRequestPreArgs, next| {
                Box::pin(async move {
                    args.request.system_prompt = vec![SystemBlock {
                        text: "overridden system".into(),
                        cache_control: None,
                    }];
                    args.request.messages = vec![AdapterMessage {
                        role: Role::User,
                        content: MessageContent::Text("overridden message".into()),
                    }];
                    next.run(args).await
                })
            },
        ))
        .unwrap();
    let handle = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .create(input())
        .unwrap();
    let report = handle.run().await;
    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert_eq!(report.turns.len(), 1);
}
