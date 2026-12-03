//! 用可控的阶段服务与扩展验证轮次执行顺序、预算结算和取消竞争。

use agent_runtime_contracts::execution_and_scheduling::*;
use agent_runtime_contracts::services::execution_and_scheduling::*;
use codeagent_plugin_agent_runtime::v2::{delegates::EmptyDelegates, loop_runtime::*};
use core_contracts::CancellationToken;
use std::sync::{Arc, Mutex};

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
#[derive(Default)]
struct Extension {
    events: Mutex<Vec<LoopEvent>>,
}
impl LoopExtension for Extension {
    fn event<'a>(&'a self, event: LoopEvent, _: &'a LoopContext) -> HookFuture<'a, ()> {
        self.events.lock().unwrap().push(event);
        Box::pin(async { Ok(()) })
    }
    fn continuation<'a>(&'a self, ctx: &'a mut LoopContext) -> HookFuture<'a, Continuation> {
        let again = ctx.turns().len() == 1;
        Box::pin(async move {
            Ok(Continuation {
                is_continue: again,
                source: "test".into(),
                reason: "retry".into(),
            })
        })
    }
}
/// 每轮只结算一次，先发布 TurnEnd 再评估续推。
#[tokio::test]
async fn turns_finalize_once_and_continue_after_turn_end() {
    let ext = Arc::new(Extension::default());
    let factory = DefaultLoopFactory::default().with_extension(ext.clone());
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
    let events = ext.events.lock().unwrap();
    assert_eq!(events.first(), Some(&LoopEvent::LoopStart));
    assert_eq!(events.last(), Some(&LoopEvent::LoopEnd));
    assert_eq!(
        events.iter().filter(|e| **e == LoopEvent::TurnEnd).count(),
        2
    );
}

/// 扩展仍请求续推时，轮数上限应阻止启动下一轮。
#[tokio::test]
async fn max_turns_blocks_requested_continuation() {
    let handle = DefaultLoopFactory::default()
        .with_limits(LoopLimits {
            max_turns: Some(1),
            ..Default::default()
        })
        .with_extension(Arc::new(Extension::default()))
        .create(input())
        .unwrap();
    let r = handle.run().await;
    assert_eq!(r.stop_reason, Some(StopReason::MaxTurns));
    assert_eq!(r.turns.len(), 1);
    assert!(!r.continuation_history[0].started_next_turn);
}

struct Failure;
impl ModelRequestDelegate for Failure {
    async fn execute_model_request(
        &self,
        _: ModelRequestInput,
        _: CancellationToken,
    ) -> Result<ModelRequestOutput, ModelRequestFailure> {
        Err(ModelRequestFailure {
            error: ModelRequestError::Failed("model down".into()),
            submitted: true,
            usage: None,
        })
    }
}
/// 模型失败后仍调用后置钩子、Finalize 和 TurnEnd。
#[tokio::test]
async fn failed_model_runs_after_finalize_and_turn_end() {
    let ext = Arc::new(Extension::default());
    let r = EngineFactory::new(EmptyDelegates, Failure, EmptyDelegates)
        .with_extension(ext.clone())
        .create(input())
        .unwrap()
        .run()
        .await;
    assert_eq!(r.outcome, LoopOutcome::Failed);
    assert!(r.turns[0].model_submitted && r.turns[0].finalize_complete);
    let events = ext.events.lock().unwrap();
    assert!(events.contains(&LoopEvent::After(Phase::ModelRequest)));
    assert!(events.contains(&LoopEvent::TurnEnd));
    assert!(!events.contains(&LoopEvent::Before(Phase::ToolExecution)));
}
struct WaitingModel(Arc<tokio::sync::Notify>);
impl ModelRequestDelegate for WaitingModel {
    async fn execute_model_request(
        &self,
        _: ModelRequestInput,
        cancel: CancellationToken,
    ) -> Result<ModelRequestOutput, ModelRequestFailure> {
        self.0.notify_one();
        cancel.cancelled().await;
        Err(ModelRequestFailure {
            error: ModelRequestError::Cancelled,
            submitted: true,
            usage: None,
        })
    }
}
struct WaitingCleanup {
    rendezvous: Arc<tokio::sync::Barrier>,
    fail: bool,
}
impl CleanupListener for WaitingCleanup {
    fn cleanup<'a>(&'a self, id: &'a RunId) -> HookFuture<'a, ()> {
        Box::pin(async move {
            assert_eq!(id.as_str(), "r");
            self.rendezvous.wait().await;
            if self.fail {
                Err("broken cleanup".into())
            } else {
                Ok(())
            }
        })
    }
}
struct RegisterCleanup(Arc<tokio::sync::Barrier>);
impl LoopExtension for RegisterCleanup {
    fn turn_start<'a>(&'a self, ctx: &'a mut LoopContext) -> HookFuture<'a, ()> {
        for fail in [false, true] {
            ctx.register_cleanup(Arc::new(WaitingCleanup {
                rendezvous: self.0.clone(),
                fail,
            }));
        }
        Box::pin(async { Ok(()) })
    }
}
/// 一个清理监听器先失败时，句柄应保持中断中直到其余监听器返回。
#[tokio::test]
async fn abort_keeps_interrupting_until_every_cleanup_and_seals_once() {
    let started = Arc::new(tokio::sync::Notify::new());
    let cleanup = Arc::new(tokio::sync::Barrier::new(3));
    let handle = Arc::new(
        EngineFactory::new(
            EmptyDelegates,
            WaitingModel(started.clone()),
            EmptyDelegates,
        )
        .with_extension(Arc::new(RegisterCleanup(cleanup.clone())))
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
    tokio::time::timeout(std::time::Duration::from_secs(3), cleanup.wait())
        .await
        .unwrap();
    let report = task.await.unwrap();
    assert_eq!(report.outcome, LoopOutcome::Interrupted);
    assert!(report.turns[0].finalize_complete);
    assert!(report.continuation_history.is_empty());
    assert!(report.cleanup.completed && !report.cleanup.safe_to_release);
    assert_eq!(report.cleanup.errors.len(), 1);
    assert_eq!(handle.snapshot().status, LoopStatus::Idle);
    assert_eq!(handle.abort(), AbortResult::AlreadyCompleted);
    assert!(!handle.run().await.cleanup.safe_to_release);
}

struct MeasuredModel;
impl ModelRequestDelegate for MeasuredModel {
    async fn execute_model_request(
        &self,
        _: ModelRequestInput,
        _: CancellationToken,
    ) -> Result<ModelRequestOutput, ModelRequestFailure> {
        Ok(ModelRequestOutput {
            submitted: true,
            tool_calls: vec!["first".into(), "second".into()],
            usage: UsageSummary {
                prompt_tokens: 3,
                ..Default::default()
            },
            ..Default::default()
        })
    }
}

/// 达到工具、token 或续推上限时保留已经提交的事实。
#[tokio::test]
async fn tool_token_and_continuation_limits_retain_work_already_submitted() {
    for (limits, reason, tools) in [
        (
            LoopLimits {
                max_tool_calls: Some(1),
                ..Default::default()
            },
            StopReason::MaxToolCalls,
            0,
        ),
        (
            LoopLimits {
                max_tokens: Some(3),
                ..Default::default()
            },
            StopReason::MaxTokens,
            2,
        ),
        (
            LoopLimits {
                max_continuations: Some(0),
                ..Default::default()
            },
            StopReason::MaxContinuations,
            2,
        ),
    ] {
        let r = EngineFactory::new(EmptyDelegates, MeasuredModel, EmptyDelegates)
            .with_limits(limits)
            .with_extension(Arc::new(Extension::default()))
            .create(input())
            .unwrap()
            .run()
            .await;
        assert_eq!(r.outcome, LoopOutcome::Stopped);
        assert_eq!(r.stop_reason, Some(reason));
        assert_eq!(r.turns.len(), 1);
        assert_eq!(r.usage.tool_calls, tools);
        assert_eq!(r.usage.prompt_tokens, 3);
    }
}
/// 阻塞中的模型服务应被时限唤醒，随后返回结算报告。
#[tokio::test]
async fn deadline_cancels_an_inflight_delegate_before_reporting() {
    let f = EngineFactory::new(
        EmptyDelegates,
        WaitingModel(Default::default()),
        EmptyDelegates,
    )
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
struct RetryModel(std::sync::atomic::AtomicBool);
impl ModelRequestDelegate for RetryModel {
    async fn execute_model_request(
        &self,
        _: ModelRequestInput,
        _: CancellationToken,
    ) -> Result<ModelRequestOutput, ModelRequestFailure> {
        if !self.0.swap(true, std::sync::atomic::Ordering::SeqCst) {
            Err(ModelRequestFailure::before_submit(
                ModelRequestError::ContextLimitExceeded("context window".into()),
            ))
        } else {
            Ok(ModelRequestOutput {
                submitted: true,
                ..Default::default()
            })
        }
    }
}

struct HistoryAssembly;
impl ContextAssemblyDelegate for HistoryAssembly {
    async fn execute_context_assembly(
        &self,
        input: ContextAssemblyInput,
        _: CancellationToken,
    ) -> Result<ContextAssemblyOutput, ContextAssemblyError> {
        if !input.history.is_empty() {
            assert_eq!(
                input.history[0].messages,
                [core_contracts::KernelMessage::User("prior messages".into())]
            );
        }
        Ok(ContextAssemblyOutput {
            messages: vec![core_contracts::KernelMessage::User("prior messages".into())],
            ..Default::default()
        })
    }
}

#[derive(Default)]
struct LastContinuation(std::sync::atomic::AtomicUsize);
impl LoopExtension for LastContinuation {
    fn continuation<'a>(&'a self, _: &'a mut LoopContext) -> HookFuture<'a, Continuation> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Box::pin(async { Ok(Default::default()) })
    }
}

/// 提交前的上下文错误可以经续推恢复，下一轮可读到前轮历史。
#[tokio::test]
async fn context_limit_before_submission_can_recover_and_history_is_preserved() {
    let last = Arc::new(LastContinuation::default());
    let r = EngineFactory::new(
        HistoryAssembly,
        RetryModel(Default::default()),
        EmptyDelegates,
    )
    .with_extension(Arc::new(Extension::default()))
    .with_extension(last.clone())
    .create(input())
    .unwrap()
    .run()
    .await;
    assert_eq!(r.outcome, LoopOutcome::Completed);
    assert_eq!(r.usage.model_requests, 1);
    assert!(!r.turns[0].model_submitted);
    assert_eq!(
        r.turns[0].phases[2].skipped,
        Some(SkipReason::PriorError(
            LoopErrorReason::ContextLimitExceeded
        ))
    );
    assert!(r.turns[0].errors[0].retryable && r.turns[0].finalize_complete);
    assert_eq!(last.0.load(std::sync::atomic::Ordering::SeqCst), 1);
}

struct UnknownUsage;
impl ModelRequestDelegate for UnknownUsage {
    async fn execute_model_request(
        &self,
        _: ModelRequestInput,
        _: CancellationToken,
    ) -> Result<ModelRequestOutput, ModelRequestFailure> {
        Ok(ModelRequestOutput {
            submitted: true,
            usage_unknown: true,
            ..Default::default()
        })
    }
}
/// 用量未知和工具额度恰好耗尽都应经过本轮结算。
#[tokio::test]
async fn unknown_usage_and_exact_tool_limit_stop_after_finalize() {
    let r = EngineFactory::new(EmptyDelegates, UnknownUsage, EmptyDelegates)
        .with_extension(Arc::new(Extension::default()))
        .create(input())
        .unwrap()
        .run()
        .await;
    assert_eq!(r.stop_reason, Some(StopReason::UnknownUsage));
    assert_eq!(r.usage.model_requests, 1);
    assert!(r.turns[0].finalize_complete);
    let r = EngineFactory::new(EmptyDelegates, MeasuredModel, EmptyDelegates)
        .with_limits(LoopLimits {
            max_tool_calls: Some(2),
            ..Default::default()
        })
        .create(input())
        .unwrap()
        .run()
        .await;
    assert_eq!(r.stop_reason, Some(StopReason::MaxToolCalls));
    assert_eq!(r.usage.tool_calls, 2);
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
    let r = EngineFactory::new(EmptyDelegates, Failure, EmptyDelegates)
        .with_extension(Arc::new(BrokenHooks))
        .with_extension(Arc::new(BrokenHooks))
        .create(input())
        .unwrap()
        .run()
        .await;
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

#[derive(Default)]
struct RecordingWaterfall {
    /// 按调用顺序保存 (钩子位置, 阶段)，以及每次拿到的 RunId 与轮数。
    calls: Mutex<Vec<(&'static str, Phase, String, usize)>>,
}
impl PhaseWaterfall for RecordingWaterfall {
    fn before<'a>(&'a self, phase: Phase, ctx: &'a mut LoopContext) -> HookFuture<'a, ()> {
        self.calls.lock().unwrap().push((
            "before",
            phase,
            ctx.run_id().to_string(),
            ctx.turns().len(),
        ));
        Box::pin(async { Ok(()) })
    }
    fn after<'a>(
        &'a self,
        phase: Phase,
        _: PhaseResult,
        ctx: &'a mut LoopContext,
    ) -> HookFuture<'a, ()> {
        self.calls.lock().unwrap().push((
            "after",
            phase,
            ctx.run_id().to_string(),
            ctx.turns().len(),
        ));
        Box::pin(async { Ok(()) })
    }
}
/// 占位接入点在三个普通 Phase 的前后各被调用一次，并拿到当前 Run 的上下文。
#[tokio::test]
async fn phase_waterfall_receives_loop_context_around_every_phase() {
    let waterfall = Arc::new(RecordingWaterfall::default());
    let report = DefaultLoopFactory::default()
        .with_phase_waterfall(waterfall.clone())
        .create(input())
        .unwrap()
        .run()
        .await;
    assert_eq!(report.outcome, LoopOutcome::Completed);
    let calls = waterfall.calls.lock().unwrap();
    assert_eq!(
        calls
            .iter()
            .map(|(hook, phase, _, _)| (*hook, *phase))
            .collect::<Vec<_>>(),
        [
            ("before", Phase::ContextAssembly),
            ("after", Phase::ContextAssembly),
            ("before", Phase::ModelRequest),
            ("after", Phase::ModelRequest),
            ("before", Phase::ToolExecution),
            ("after", Phase::ToolExecution),
        ]
    );
    // 借用指向的是引擎持有的同一份 LoopContext：RunId 与当前轮数都能读到。
    assert!(
        calls
            .iter()
            .all(|(_, _, run_id, turns)| run_id == "r" && *turns == 0)
    );
}

/// 接入点在 Before 返回错误时阻止处理器，After 仍被调用并看到“未执行”结果。
#[tokio::test]
async fn phase_waterfall_before_error_blocks_handler_and_after_still_runs() {
    struct Reject;
    impl PhaseWaterfall for Reject {
        fn before<'a>(&'a self, phase: Phase, _: &'a mut LoopContext) -> HookFuture<'a, ()> {
            Box::pin(async move {
                if phase == Phase::ModelRequest {
                    Err("waterfall rejected".into())
                } else {
                    Ok(())
                }
            })
        }
        fn after<'a>(
            &'a self,
            phase: Phase,
            result: PhaseResult,
            ctx: &'a mut LoopContext,
        ) -> HookFuture<'a, ()> {
            ctx.payload
                .extras
                .insert(format!("after:{phase:?}"), format!("{result:?}"));
            Box::pin(async { Ok(()) })
        }
    }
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
    struct Forbidden;
    impl ModelRequestDelegate for Forbidden {
        async fn execute_model_request(
            &self,
            _: ModelRequestInput,
            _: CancellationToken,
        ) -> Result<ModelRequestOutput, ModelRequestFailure> {
            unreachable!("handler must not run after the Before waterfall failed")
        }
    }
    let ext = Arc::new(ReadExtras::default());
    let r = EngineFactory::new(EmptyDelegates, Forbidden, EmptyDelegates)
        .with_extension(ext.clone())
        .with_phase_waterfall(Arc::new(Reject))
        .create(input())
        .unwrap()
        .run()
        .await;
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

struct PendingContinuation {
    started: tokio::sync::Notify,
    release: tokio::sync::Notify,
}
impl LoopExtension for PendingContinuation {
    fn continuation<'a>(&'a self, _: &'a mut LoopContext) -> HookFuture<'a, Continuation> {
        Box::pin(async move {
            self.started.notify_one();
            self.release.notified().await;
            Ok(Continuation {
                is_continue: true,
                source: "test".into(),
                reason: "resume".into(),
            })
        })
    }
}
/// 暂停续推钩子，让取消先被受理，再检查没有开启下一轮。
#[tokio::test]
async fn accepted_abort_blocks_continuation_that_is_already_pending() {
    let extension = Arc::new(PendingContinuation {
        started: Default::default(),
        release: Default::default(),
    });
    let handle = Arc::new(
        DefaultLoopFactory::default()
            .with_extension(extension.clone())
            .create(input())
            .unwrap(),
    );
    let run = handle.clone();
    let task = tokio::spawn(async move { run.run().await });
    extension.started.notified().await;
    assert_eq!(handle.abort(), AbortResult::Accepted);
    extension.release.notify_one();
    let r = task.await.unwrap();
    assert_eq!(r.outcome, LoopOutcome::Interrupted);
    assert_eq!(r.turns.len(), 1);
    assert!(
        r.continuation_history
            .iter()
            .all(|decision| !decision.started_next_turn)
    );
}
#[derive(Default)]
struct EndCleanup {
    calls: std::sync::atomic::AtomicUsize,
    completed: tokio::sync::Notify,
}
impl CleanupListener for EndCleanup {
    fn cleanup<'a>(&'a self, _: &'a RunId) -> HookFuture<'a, ()> {
        Box::pin(async move {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.completed.notify_one();
            Err("end resource still in use".into())
        })
    }
}
#[derive(Default)]
struct WaitingEnd {
    started: tokio::sync::Notify,
    cleanup: Arc<EndCleanup>,
}
impl LoopExtension for WaitingEnd {
    fn turn_start<'a>(&'a self, ctx: &'a mut LoopContext) -> HookFuture<'a, ()> {
        ctx.register_cleanup(self.cleanup.clone());
        Box::pin(async { Ok(()) })
    }
    fn event<'a>(&'a self, event: LoopEvent, ctx: &'a LoopContext) -> HookFuture<'a, ()> {
        Box::pin(async move {
            if event == LoopEvent::LoopEnd {
                self.started.notify_one();
                ctx.cancelled().await;
                self.cleanup.completed.notified().await;
            }
            Ok(())
        })
    }
}
async fn cancellation_in_loop_end(deadline: bool) {
    let listener = Arc::new(WaitingEnd::default());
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
    assert!(report.cleanup.completed && !report.cleanup.safe_to_release);
    assert_eq!(report.cleanup.errors.len(), 1);
    assert_eq!(
        listener
            .cleanup
            .calls
            .load(std::sync::atomic::Ordering::SeqCst),
        1
    );
    assert_eq!(handle.status(), LoopStatus::Idle);
}
/// 在 LoopEnd 观察者等待期间取消，仍须等待已登记的清理。
#[tokio::test]
async fn late_abort_in_loop_end_waits_for_registered_cleanup() {
    cancellation_in_loop_end(false).await;
}
/// 让时限在 LoopEnd 期间到达，验证迟到的超时也执行清理。
#[tokio::test]
async fn late_deadline_in_loop_end_waits_for_registered_cleanup() {
    cancellation_in_loop_end(true).await;
}

struct ObserveSettled;
impl LoopExtension for ObserveSettled {
    fn turn_end<'a>(&'a self, ctx: &'a mut LoopContext) -> HookFuture<'a, ()> {
        assert!(ctx.current_turn().succeeded && ctx.current_turn().finalize_complete);
        Box::pin(async { Ok(()) })
    }
    fn event<'a>(&'a self, event: LoopEvent, ctx: &'a LoopContext) -> HookFuture<'a, ()> {
        Box::pin(async move {
            if event == LoopEvent::TurnEnd {
                assert!(ctx.current_turn().succeeded && ctx.current_turn().finalize_complete);
                Err("observer failed".into())
            } else {
                Ok(())
            }
        })
    }
}
/// 观察者先读到已结算的业务成功，其自身失败随后进入最终报告。
#[tokio::test]
async fn turn_end_observes_settled_success_before_observer_error_is_recorded() {
    let r = DefaultLoopFactory::default()
        .with_extension(Arc::new(ObserveSettled))
        .create(input())
        .unwrap()
        .run()
        .await;
    assert_eq!(r.outcome, LoopOutcome::Failed);
    assert_eq!(r.turns[0].errors[0].phase, ErrorPhase::TurnEnd);
    assert!(!r.turns[0].succeeded);
}

#[derive(Clone)]
struct RecordingAssembly(Arc<Mutex<Vec<PromptPart>>>);

impl ContextAssemblyDelegate for RecordingAssembly {
    async fn execute_context_assembly(
        &self,
        input: ContextAssemblyInput,
        _: CancellationToken,
    ) -> Result<ContextAssemblyOutput, ContextAssemblyError> {
        *self.0.lock().unwrap() = input.prompt.parts.clone();
        Ok(ContextAssemblyOutput {
            messages: vec![core_contracts::KernelMessage::User(input.prompt.text)],
            ..Default::default()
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
    let report = EngineFactory::new(
        RecordingAssembly(seen.clone()),
        EmptyDelegates,
        EmptyDelegates,
    )
    .create(loop_input)
    .unwrap()
    .run()
    .await;
    assert_eq!(report.outcome, LoopOutcome::Completed);
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    assert!(matches!(&seen[1], PromptPart::File { .. }));
}
