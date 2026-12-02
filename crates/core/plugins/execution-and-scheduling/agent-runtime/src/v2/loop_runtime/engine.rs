//! 编排每轮阶段、Finalize 和续推，在 Run 结束前汇总监听器清理结果。

use super::*;
use futures_util::{FutureExt, future::join_all};
use std::panic::AssertUnwindSafe;

/// 并行等待全部监听器，单个监听器失败或 panic 都记入报告。
pub(super) async fn run_cleanup(
    listeners: &[Arc<dyn CleanupListener>],
    run_id: &RunId,
) -> CleanupReport {
    let futures = listeners.iter().map(|listener| async {
        match AssertUnwindSafe(async { listener.cleanup(run_id).await })
            .catch_unwind()
            .await
        {
            Ok(result) => result,
            Err(_) => Err("cleanup listener panicked".to_owned()),
        }
    });
    let errors: Vec<_> = join_all(futures)
        .await
        .into_iter()
        .filter_map(Result::err)
        .map(|message| LoopError {
            turn_id: None,
            phase: ErrorPhase::Cleanup,
            reason: LoopErrorReason::CleanupFailed,
            retryable: false,
            message,
        })
        .collect();
    CleanupReport {
        completed: true,
        safe_to_release: errors.is_empty(),
        errors,
    }
}

impl<C: ContextAssemblyDelegate, M: ModelRequestDelegate, T: ToolExecutionDelegate>
    EngineFactory<C, M, T>
{
    /// 按注册顺序通知各扩展并归集错误，使后续观察者仍能读取事件。
    pub(super) async fn event(&self, event: LoopEvent, ctx: &mut LoopContext) -> bool {
        let mut ok = true;
        for e in &self.extensions {
            if let Err(error) = e.event(event, ctx).await {
                ctx.record_error(event.into(), LoopErrorReason::Event, error);
                ok = false;
            }
        }
        ok
    }

    /// 开启新一轮前与取消操作共用控制锁，避免已受理取消后再启动续推。
    pub(super) async fn run_turns(&self, ctx: &mut LoopContext, control: &Mutex<Control>) {
        if ctx.stopped() {
            return;
        }
        if !self.event(LoopEvent::LoopStart, ctx).await {
            ctx.fatal = true;
            return;
        }
        loop {
            // Opening a turn and accepting an abort share one linearization point.
            {
                let mut current = control.lock().unwrap();
                if current.status != LoopStatus::Running || !ctx.allow_turn() {
                    break;
                }
                ctx.open_turn();
                current.turn_count = current.turn_count.saturating_add(1);
            }
            self.run_turn(ctx).await;
            if ctx.fatal || ctx.stopped() {
                break;
            }
            let mut next = Continuation::default();
            for ext in &self.extensions {
                if ctx.stopped() {
                    break;
                }
                match ext.continuation(ctx).await {
                    Ok(result) if result.is_continue => {
                        next = result;
                        break;
                    }
                    Ok(_) => {}
                    Err(error) => {
                        ctx.record_error(
                            ErrorPhase::Continuation,
                            LoopErrorReason::ContinuationFailed,
                            error,
                        );
                        ctx.fatal = true;
                        break;
                    }
                }
            }
            let again = next.is_continue;
            ctx.record_continuation(next);
            if !again {
                if ctx.recoverable {
                    ctx.fatal = true;
                }
                break;
            }
            tokio::task::yield_now().await;
        }
    }

    /// 已开启的 Turn 始终进入 Finalize 和 TurnEnd，结算后归档本轮数据。
    async fn run_turn(&self, ctx: &mut LoopContext) {
        for ext in &self.extensions {
            if ctx.stopped() {
                break;
            }
            if let Err(e) = ext.turn_start(ctx).await {
                ctx.record_error(ErrorPhase::TurnStart, LoopErrorReason::BeforeHook, e);
                ctx.fatal = true;
                break;
            }
        }
        if !self.event(LoopEvent::TurnStart, ctx).await {
            ctx.fatal = true;
        }
        let mut proceed = true;
        for phase in [
            Phase::ContextAssembly,
            Phase::ModelRequest,
            Phase::ToolExecution,
        ] {
            if proceed && !ctx.fatal && !ctx.stopped() {
                proceed = self.execute_phase(phase, ctx).await;
            } else {
                ctx.current.phases.push(PhaseRecord {
                    phase,
                    result: PhaseResult::NotExecuted,
                    skipped: Some(ctx.skip_reason()),
                });
            }
        }

        // Finalize and Turn End settle an opened turn even after abort or failure.
        let mut complete = true;
        for ext in &self.extensions {
            if let Err(e) = ext.finalize(ctx).await {
                ctx.record_error(ErrorPhase::Finalize, LoopErrorReason::FinalizeIncomplete, e);
                complete = false;
                ctx.fatal = true;
            }
        }
        ctx.current.finalize_complete = complete;
        ctx.check_final_budget();
        ctx.current.stop_reason = ctx.report.stop_reason.clone();
        ctx.current.succeeded = ctx.current.errors.is_empty() && !ctx.stopped();
        for ext in &self.extensions {
            if let Err(e) = ext.turn_end(ctx).await {
                ctx.record_error(ErrorPhase::TurnEnd, LoopErrorReason::AfterHook, e);
                ctx.fatal = true;
            }
        }
        if !self.event(LoopEvent::TurnEnd, ctx).await {
            ctx.fatal = true;
        }
        ctx.current.succeeded = ctx.current.errors.is_empty() && !ctx.stopped();
        ctx.current.stop_reason = ctx.report.stop_reason.clone();
        ctx.report.turns.push(ctx.current.clone());
        ctx.history.push(std::mem::take(&mut ctx.data));
    }
}
