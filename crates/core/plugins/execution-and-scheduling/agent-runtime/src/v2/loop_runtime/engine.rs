//! 编排每轮阶段、Finalize 和续推，在 Run 结束前汇总监听器清理结果。

use super::*;
use futures_util::{FutureExt, future::join_all};
use std::panic::AssertUnwindSafe;

// TODO 删除cleanup 相关逻辑
/// 并行等待全部监听器，单个监听器失败或 panic 都记入报告。
pub(super) async fn run_cleanup(
    listeners: &[Arc<dyn CleanupListener>],
    run_id: &RunId,
) -> CleanupReport {
    let futures = listeners.iter().map(|listener| async {
        AssertUnwindSafe(async { listener.cleanup(run_id).await })
            .catch_unwind()
            .await
            .unwrap_or_else(|_| Err("cleanup listener panicked".to_owned()))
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

impl EngineFactory {
    pub(super) fn emit_stage(&self, ctx: &LoopContext, stage: LoopStage) {
        if self.plugin_ctx.is_some() {
            let _ = self
                .plugin_ctx
                .as_ref()
                .unwrap()
                .emit::<LoopStageEvent>(LoopStageNotification::new(ctx, stage));
        }
    }

    /// 开启新一轮前与取消操作共用控制锁，避免已受理取消后再启动续推。
    pub(super) async fn run_turns(&self, ctx: &mut LoopContext, control: &Mutex<Control>) {
        if ctx.stopped() {
            return;
        }
        self.emit_stage(ctx, LoopStage::LoopStart);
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

    /// 已开启的 Turn 始终发出 TurnEnd 并完成结算。
    async fn run_turn(&self, ctx: &mut LoopContext) {
        self.turn_start(ctx).await;
        self.run_context_assembly(ctx).await;
        self.run_llm_request(ctx).await;
        self.run_tool_execution(ctx).await;
        self.turn_end(ctx).await;
        self.finalize(ctx).await;
    }

    async fn turn_start(&self, ctx: &mut LoopContext) {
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
        self.emit_stage(ctx, LoopStage::TurnStart);
    }

    async fn turn_end(&self, ctx: &mut LoopContext) {
        ctx.check_final_budget();
        ctx.current.stop_reason = ctx.report.stop_reason.clone();
        ctx.current.succeeded = ctx.current.errors.is_empty() && !ctx.stopped();
        for ext in &self.extensions {
            if let Err(e) = ext.turn_end(ctx).await {
                ctx.record_error(ErrorPhase::TurnEnd, LoopErrorReason::AfterHook, e);
                ctx.fatal = true;
            }
        }
        self.emit_stage(ctx, LoopStage::TurnEnd);
    }

    async fn finalize(&self, ctx: &mut LoopContext) {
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
        ctx.current.succeeded = ctx.current.errors.is_empty() && !ctx.stopped();
        ctx.current.stop_reason = ctx.report.stop_reason.clone();
        ctx.remember_model_exchange();
        ctx.report.turns.push(ctx.current.clone());
        ctx.history.push(std::mem::take(&mut ctx.payload.turn));
        self.emit_stage(
            ctx,
            LoopStage::Finalized {
                finalize_complete: ctx.current.finalize_complete,
                succeeded: ctx.current.succeeded,
                stop_reason: ctx.current.stop_reason.clone(),
            },
        );
    }
}
