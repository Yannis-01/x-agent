//! 管理单个 Run 的执行、取消、状态查询和报告结算。

use super::{LoopContext, LoopEngine, LoopLifecycleStage, LoopStage};
use agent_runtime_contracts::execution_and_scheduling::{
    AbortResult, CleanupReport, ErrorPhase, LoopError, LoopErrorReason, LoopInput, LoopOutcome,
    LoopReport, LoopSnapshot, LoopStatus, RunId,
};
use agent_runtime_contracts::services::execution_and_scheduling::LoopHandle;
use cordis_plugin_sdk::PluginRunContext;
use std::sync::Mutex;

#[cfg(test)]
#[path = "../../../tests/unit/v2/loop_runtime/handle.rs"]
mod tests;

/// `run` 与 `abort` 共用的线性化状态，保证同一句柄最多成功执行一次。
struct Control {
    /// 瞬时状态机：Idle → Running → Interrupting → Idle。
    status: LoopStatus,
    /// 收尾后封口，拒绝再次运行，并让 abort 回答 AlreadyCompleted。
    sealed: bool,
    /// 已开启的 Turn 数，供运行中的 snapshot 读取。
    turn_count: u32,
}
/// 驱动单个 Run 的一次性句柄；收尾期间仍可从其他任务查询和取消。
pub struct DefaultLoopHandle {
    /// 本次 Run 的固定输入：五级身份、prompt、共享上下文快照和独立取消令牌；
    /// run 不再接受新参数，报告归属校验也依赖这里的标识。
    input: LoopInput,
    /// 装配好的执行环境：上下文、模型、工具服务、扩展链与预算，创建句柄时按值复制共享。
    engine: LoopEngine,
    /// 运行期共享控制面；临界区极短且不跨 await，使 run 可被并发查询和取消。
    control: Mutex<Control>,
    /// Loop 所处 Cordis 宿主的运行上下文，由工厂在创建时复制；未注入时为 `None`。
    plugin_ctx: Option<PluginRunContext>,
}

impl DefaultLoopHandle {
    pub(super) fn new(input: LoopInput, engine: LoopEngine) -> Self {
        let plugin_ctx = engine.plugin_ctx.clone();
        Self {
            input,
            engine,
            control: Mutex::new(Control {
                status: LoopStatus::Idle,
                sealed: false,
                turn_count: 0,
            }),
            plugin_ctx,
        }
    }

    /// 在取消操作使用的同一把锁下检查并开启新一轮。
    pub(super) fn try_open_turn(&self, ctx: &mut LoopContext) -> bool {
        let mut control = self.control.lock().unwrap();
        if control.status != LoopStatus::Running || !ctx.allow_turn() {
            return false;
        }
        ctx.open_turn();
        control.turn_count = control.turn_count.saturating_add(1);
        true
    }

    /// 读取本次 Run 的宿主运行上下文；工厂未注入时返回 `None`。
    pub fn plugin_ctx(&self) -> Option<&PluginRunContext> {
        self.plugin_ctx.as_ref()
    }
}

impl LoopHandle for DefaultLoopHandle {
    async fn run(&self) -> LoopReport {
        {
            let mut control = self.control.lock().unwrap();
            if control.sealed || control.status != LoopStatus::Idle {
                let mut r = LoopContext::new(self.input.clone(), self.engine.limits.clone()).report;
                r.outcome = LoopOutcome::Failed;
                r.cleanup = CleanupReport::default();
                r.errors.push(LoopError {
                    turn_id: None,
                    phase: ErrorPhase::LoopStart,
                    reason: LoopErrorReason::HandleAlreadyStarted,
                    retryable: false,
                    message: "loop handle already started".to_owned(),
                });
                return r;
            }
            control.status = LoopStatus::Running;
        }
        let mut ctx = LoopContext::new(self.input.clone(), self.engine.limits.clone());
        self.execute(&mut ctx).await;
        ctx.report
    }
    fn run_id(&self) -> &RunId {
        &self.input.run_id
    }
    fn status(&self) -> LoopStatus {
        self.control.lock().unwrap().status
    }
    fn snapshot(&self) -> LoopSnapshot {
        let c = self.control.lock().unwrap();
        LoopSnapshot {
            run_id: self.input.run_id.clone(),
            status: c.status,
            turn_count: c.turn_count,
        }
    }
    fn abort(&self) -> AbortResult {
        let mut c = self.control.lock().unwrap();
        match c.status {
            LoopStatus::Interrupting => AbortResult::AlreadyStopping,
            LoopStatus::Idle if !c.sealed => AbortResult::Rejected,
            LoopStatus::Running if !c.sealed => {
                c.status = LoopStatus::Interrupting;
                self.input.cancellation.cancel();
                AbortResult::Accepted
            }
            _ => AbortResult::AlreadyCompleted,
        }
    }
}

impl DefaultLoopHandle {
    async fn execute(&self, ctx: &mut LoopContext) {
        self.engine.run_turns(ctx, self).await;
        self.engine
            .lifecycle_waterfall(ctx, LoopLifecycleStage::BeforeLoopEnd)
            .await;
        self.finish_report(ctx);
        self.engine.emit_stage(
            ctx,
            LoopStage::LoopEnd {
                outcome: ctx.report.outcome.clone(),
                stop_reason: ctx.report.stop_reason.clone(),
                turn_count: ctx.report.turns.len(),
            },
        );
    }

    fn finish_report(&self, ctx: &mut LoopContext) {
        // 取消请求和 Run 结算共用控制锁。
        let mut control = self.control.lock().unwrap();
        control.sealed = true;
        ctx.report.outcome = if ctx.is_cancelled() {
            LoopOutcome::Interrupted
        } else if ctx.fatal {
            LoopOutcome::Failed
        } else if ctx.report.stop_reason.is_some() {
            LoopOutcome::Stopped
        } else {
            LoopOutcome::Completed
        };
        if ctx.report.outcome == LoopOutcome::Completed {
            ctx.report.reply = ctx
                .history
                .last()
                .map(|turn| &turn.model_response)
                .filter(|reply| !reply.is_empty())
                .cloned();
        }
        control.status = LoopStatus::Idle;
    }
}
