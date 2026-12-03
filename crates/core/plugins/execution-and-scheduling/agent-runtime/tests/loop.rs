//! 用可控的阶段服务与扩展验证轮次执行顺序、预算结算和取消竞争。

use agent_runtime_contracts::execution_and_scheduling::*;
use agent_runtime_contracts::services::execution_and_scheduling::*;
use codeagent_plugin_agent_runtime::v2::loop_runtime::*;
use cordis_plugin_sdk::{CallbackError, InjectSpec, Listener, PluginRunContext, Runtime};
use core_contracts::{CancellationToken, ErrorCategory, ModelFailure, ModelFailureDetail};
use model_access_contracts::inference::{self, Chunk, CoreError, LlmRuntimeApi};
use std::sync::{Arc, Mutex};

#[path = "support/loop_services.rs"]
mod loop_services;
use loop_services::{TestModel, loop_context, model_context, prepared, reply};

fn input() -> LoopInput {
    LoopInput {
        runtime_id: "rt".into(),
        session_id: "s".into(),
        agent_instance_id: "a".into(),
        submission_id: "sub".into(),
        run_id: "r".into(),
        agent_context: Default::default(),
        prompt: Prompt::text("hello"),
        cancellation: CancellationToken::new(),
    }
}
fn continue_after_first_turn(plugin_ctx: &PluginRunContext) {
    plugin_ctx
        .on::<LoopContinuationWaterfall>(Listener::around(
            |_, input: LoopContinuationInput, next| {
                Box::pin(async move {
                    assert!(input.turn.finalize_complete);
                    if input.turn_count == 1 {
                        Ok(Continuation {
                            is_continue: true,
                            source: "test".into(),
                            reason: "retry".into(),
                        })
                    } else {
                        next.run(input).await
                    }
                })
            },
        ))
        .unwrap();
}

fn observe_stages(ctx: &PluginRunContext) -> Arc<Mutex<Vec<LoopStageNotification>>> {
    let notifications = Arc::new(Mutex::new(Vec::new()));
    let observed = notifications.clone();
    ctx.on::<LoopStageEvent>(Listener::sync(move |_, notice| {
        observed.lock().unwrap().push(notice);
        Ok(())
    }))
    .unwrap();
    notifications
}

/// 每轮只结算一次，先发布 TurnEnd 再评估续推。
#[tokio::test]
async fn turns_finalize_once_and_continue_after_turn_end() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (plugin_ctx, _fiber) = loop_context(&runtime, InjectSpec::none()).await;
    let notifications = observe_stages(&plugin_ctx);
    let observed = notifications.clone();
    plugin_ctx
        .on::<LoopContinuationWaterfall>(Listener::around(
            move |_, input: LoopContinuationInput, next| {
                let observed = observed.clone();
                Box::pin(async move {
                    assert!(observed.lock().unwrap().iter().any(|notice| {
                        notice.turn_id.as_ref() == Some(&input.turn.turn_id)
                            && matches!(notice.stage, LoopStage::Finalized { .. })
                    }));
                    next.run(input).await
                })
            },
        ))
        .unwrap();
    continue_after_first_turn(&plugin_ctx);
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
    assert!(report.continuation_history[0].started_next_turn);
    assert_eq!(report.continuation_history[0].source, "test");
    assert_eq!(report.continuation_history[0].reason, "retry");
    assert!(!report.continuation_history[1].is_continue);
    let notices = notifications.lock().unwrap();
    assert_eq!(notices.first().unwrap().stage, LoopStage::LoopStart);
    assert_eq!(
        notices.last().unwrap().stage,
        LoopStage::LoopEnd {
            outcome: LoopOutcome::Completed,
            stop_reason: None,
            turn_count: 2,
        }
    );
    assert_eq!(notices.first().unwrap().turn_id, None);
    assert_eq!(notices.last().unwrap().turn_id, None);
    let turn_ids: Vec<_> = notices
        .iter()
        .filter(|notice| notice.stage == LoopStage::TurnEnd)
        .map(|notice| notice.turn_id.clone().unwrap())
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
            .all(|notice| notice.session_id == report.session_id && notice.run_id == report.run_id)
    );
}

/// 扩展仍请求续推时，轮数上限应阻止启动下一轮。
#[tokio::test]
async fn max_turns_blocks_requested_continuation() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (plugin_ctx, _fiber) = loop_context(&runtime, InjectSpec::none()).await;
    continue_after_first_turn(&plugin_ctx);
    let handle = DefaultLoopFactory::default()
        .with_plugin_ctx(plugin_ctx)
        .with_limits(LoopLimits {
            max_turns: Some(1),
            ..Default::default()
        })
        .create(input())
        .unwrap();
    let r = handle.run().await;
    assert_eq!(r.stop_reason, Some(StopReason::MaxTurns));
    assert_eq!(r.turns.len(), 1);
    assert!(!r.continuation_history[0].started_next_turn);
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
        notice.stage,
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
            .any(|notice| notice.stage == LoopStage::TurnEnd)
    );
    assert!(notices.iter().any(|notice| matches!(
        notice.stage,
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
            .any(|notice| notice.stage == LoopStage::Before(Phase::ToolExecution))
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

fn measured_model() -> impl LlmRuntimeApi {
    TestModel(|_| {
        Ok(prepared(|_| {
            futures_util::stream::iter([reply(Vec::new(), 3)]).boxed()
        }))
    })
}

/// 达到 token 或续推上限时保留模型提交和用量。
#[tokio::test]
async fn token_and_continuation_limits_retain_work_already_submitted() {
    for (limits, reason) in [
        (
            LoopLimits {
                max_tokens: Some(3),
                ..Default::default()
            },
            StopReason::MaxTokens,
        ),
        (
            LoopLimits {
                max_continuations: Some(0),
                ..Default::default()
            },
            StopReason::MaxContinuations,
        ),
    ] {
        let (_runtime, plugin_ctx) = model_context(measured_model()).await;
        continue_after_first_turn(&plugin_ctx);
        let handle = LoopEngine::new()
            .with_plugin_ctx(plugin_ctx)
            .with_limits(limits)
            .create(input())
            .unwrap();
        let r = handle.run().await;
        assert_eq!(r.outcome, LoopOutcome::Stopped);
        assert_eq!(r.stop_reason, Some(reason));
        assert_eq!(r.turns.len(), 1);
        assert_eq!(r.usage.model_requests, 1);
        assert_eq!(r.usage.prompt_tokens, 3);
    }
}
/// 阻塞中的模型服务应被时限唤醒，随后返回结算报告。
#[tokio::test]
async fn deadline_cancels_an_inflight_model_before_reporting() {
    let (_runtime, plugin_ctx) = model_context(waiting_model(Default::default())).await;
    let f = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .with_limits(LoopLimits {
            max_duration: Some(std::time::Duration::from_millis(10)),
            ..Default::default()
        });
    let r = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        f.create(input()).unwrap().run(),
    )
    .await
    .unwrap();
    assert_eq!(r.outcome, LoopOutcome::Stopped);
    assert_eq!(r.stop_reason, Some(StopReason::MaxDuration));
    assert!(r.turns[0].finalize_complete);
}
/// 模型返回有已知用量的上下文超限后可经续推恢复。
#[tokio::test]
async fn context_limit_can_recover_with_known_usage() {
    let last = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let attempted = std::sync::atomic::AtomicBool::new(false);
    let model = TestModel(move |_| {
        let retry = attempted.swap(true, std::sync::atomic::Ordering::SeqCst);
        Ok(prepared(move |_| {
            let chunk = if retry {
                reply(Vec::new(), 0)
            } else {
                let error = ModelFailure::from_detail(ModelFailureDetail::ContextWindowExceeded)
                    .with_usage(Some(inference::ModelUsage::default()));
                Chunk::Finish(Err(error.into()))
            };
            futures_util::stream::iter([chunk]).boxed()
        }))
    });
    let (_runtime, plugin_ctx) = model_context(model).await;
    continue_after_first_turn(&plugin_ctx);
    let observed = last.clone();
    plugin_ctx
        .on::<LoopContinuationWaterfall>(Listener::around(
            move |_, input: LoopContinuationInput, next| {
                observed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Box::pin(next.run(input))
            },
        ))
        .unwrap();
    let handle = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .create(input())
        .unwrap();
    let r = handle.run().await;
    assert_eq!(r.outcome, LoopOutcome::Completed);
    assert_eq!(r.usage.model_requests, 2);
    assert!(r.turns[0].model_submitted);
    assert_eq!(
        r.turns[0].phases[2].skipped,
        Some(SkipReason::PriorError(
            LoopErrorReason::ContextLimitExceeded
        ))
    );
    assert!(r.turns[0].errors[0].retryable && r.turns[0].finalize_complete);
    assert_eq!(last.load(std::sync::atomic::Ordering::SeqCst), 1);
}

/// 用量未知时仍完成本轮结算。
#[tokio::test]
async fn unknown_usage_stops_after_finalize() {
    let (_runtime, plugin_ctx) = model_context(failure()).await;
    let handle = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .create(input())
        .unwrap();
    let r = handle.run().await;
    assert_eq!(r.stop_reason, Some(StopReason::UnknownUsage));
    assert_eq!(r.usage.model_requests, 1);
    assert!(r.turns[0].finalize_complete);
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
    assert!(r.continuation_history.is_empty());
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

/// 暂停续推监听器，让取消先被受理，再检查没有开启下一轮。
#[tokio::test]
async fn accepted_abort_blocks_continuation_that_is_already_pending() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (plugin_ctx, _fiber) = loop_context(&runtime, InjectSpec::none()).await;
    let started = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let (listener_started, listener_release) = (started.clone(), release.clone());
    plugin_ctx
        .on::<LoopContinuationWaterfall>(Listener::around(move |_, _, _| {
            let (started, release) = (listener_started.clone(), listener_release.clone());
            Box::pin(async move {
                started.notify_one();
                release.notified().await;
                Ok(Continuation {
                    is_continue: true,
                    source: "test".into(),
                    reason: "resume".into(),
                })
            })
        }))
        .unwrap();
    let handle = Arc::new(
        DefaultLoopFactory::default()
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
    assert!(
        r.continuation_history
            .iter()
            .all(|decision| !decision.started_next_turn)
    );
}
#[tokio::test]
async fn continuation_waterfall_error_fails_the_run_after_finalize() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (plugin_ctx, _fiber) = loop_context(&runtime, InjectSpec::none()).await;
    plugin_ctx
        .on::<LoopContinuationWaterfall>(Listener::around(|_, _, _| {
            Box::pin(async { Err(CallbackError::new("continuation failed")) })
        }))
        .unwrap();
    let report = DefaultLoopFactory::default()
        .with_plugin_ctx(plugin_ctx)
        .create(input())
        .unwrap()
        .run()
        .await;
    assert_eq!(report.outcome, LoopOutcome::Failed);
    assert_eq!(report.turns.len(), 1);
    assert!(report.turns[0].finalize_complete);
    assert_eq!(report.errors[0].phase, ErrorPhase::Continuation);
    assert_eq!(report.errors[0].reason, LoopErrorReason::ContinuationFailed);
    assert!(!report.continuation_history[0].started_next_turn);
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
async fn cancellation_in_finalize(deadline: bool) {
    let listener = Arc::new(WaitingFinalize::default());
    let limits = LoopLimits {
        max_duration: deadline.then(|| std::time::Duration::from_millis(30)),
        ..Default::default()
    };
    let handle = Arc::new(
        DefaultLoopFactory::default()
            .with_limits(limits)
            .with_extension(listener.clone())
            .create(input())
            .unwrap(),
    );
    let run = handle.clone();
    let task = tokio::spawn(async move { run.run().await });
    listener.started.notified().await;
    if !deadline {
        assert_eq!(handle.abort(), AbortResult::Accepted);
    }
    let report = tokio::time::timeout(std::time::Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        report.outcome,
        if deadline {
            LoopOutcome::Stopped
        } else {
            LoopOutcome::Interrupted
        }
    );
    if deadline {
        assert_eq!(report.stop_reason, Some(StopReason::MaxDuration));
    }
    assert!(report.turns[0].finalize_complete);
    assert_eq!(handle.status(), LoopStatus::Idle);
}
/// 在 Finalize 等待期间受理显式取消，报告为 Interrupted。
#[tokio::test]
async fn late_abort_in_finalize_returns_interrupted() {
    cancellation_in_finalize(false).await;
}
/// 在 Finalize 等待期间达到时限，报告为 Stopped。
#[tokio::test]
async fn late_deadline_in_finalize_returns_stopped() {
    cancellation_in_finalize(true).await;
}

struct ObserveSettled;
impl LoopExtension for ObserveSettled {
    fn turn_end<'a>(&'a self, ctx: &'a mut LoopContext) -> HookFuture<'a, ()> {
        assert!(ctx.current_turn().succeeded && !ctx.current_turn().finalize_complete);
        Box::pin(async { Ok(()) })
    }
}

/// 通知监听器失败时，Turn 仍应完成结算。
#[tokio::test]
async fn turn_end_notification_failure_does_not_fail_the_run() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (ctx, _fiber) = loop_context(&runtime, InjectSpec::none()).await;
    let notifications = observe_stages(&ctx);
    ctx.on::<LoopStageEvent>(Listener::sync(|_, notice: LoopStageNotification| {
        if notice.stage == LoopStage::TurnEnd {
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
        notice.stage,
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
    let report = LoopEngine::new()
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
