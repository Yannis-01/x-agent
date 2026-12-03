//! 为每次 Run 创建单独句柄，分别处理业务执行、取消受理和最终资源清理。

mod context;
mod context_assembly_invoke;
mod engine;
mod events;
mod extensions;
mod llm_request_invoke;
mod phases;
mod tool_execution_invoke;

pub use agent_runtime_contracts::execution_and_scheduling::{
    Continuation, LoopLimits, LoopPayload, LoopTurn, Phase, PhaseResult,
};
pub use context::LoopContext;
pub use events::{
    LoopPhaseHook, LoopPhaseWaterfall, LoopStage, LoopStageEvent, LoopStageNotification,
};
pub use extensions::{CleanupListener, HookFuture, LoopExtension};

use crate::v2::conversation_history::ConversationHistory;
use agent_runtime_contracts::execution_and_scheduling::*;
use agent_runtime_contracts::services::execution_and_scheduling::{LoopFactory, LoopHandle};
use cordis_plugin_sdk::PluginRunContext;
use std::sync::{Arc, Mutex};

/// 默认 Loop 的具体工厂类型。
pub type DefaultLoopFactory = EngineFactory;

/// 复用已装配的阶段服务和扩展，每次创建句柄时重新绑定 Run。
#[derive(Clone)]
pub struct EngineFactory {
    extensions: Vec<Arc<dyn LoopExtension>>,
    limits: LoopLimits,
    /// Loop 所处 Cordis 宿主的运行上下文；创建句柄时按值复制，未注入时为 `None`。
    plugin_ctx: Option<PluginRunContext>,
    conversation_history: Option<ConversationHistory>,
}
impl Default for EngineFactory {
    fn default() -> Self {
        Self::new()
    }
}
impl EngineFactory {
    pub fn new() -> Self {
        Self {
            extensions: Vec::new(),
            limits: LoopLimits::default(),
            plugin_ctx: None,
            conversation_history: None,
        }
    }
    /// 设置新建 Run 使用的预算，计数在各个 Run 内独立。
    pub fn with_limits(mut self, limits: LoopLimits) -> Self {
        self.limits = limits;
        self
    }
    /// 按优先级注册扩展，同一优先级保持原注册顺序。
    pub fn with_extension(mut self, extension: Arc<dyn LoopExtension>) -> Self {
        self.extensions.push(extension);
        self.extensions.sort_by_key(|e| e.priority());
        self
    }
    pub(crate) fn with_conversation_history(mut self, history: ConversationHistory) -> Self {
        self.conversation_history = Some(history);
        self
    }
    /// 绑定 Loop 所处 Cordis 宿主的运行上下文；之后创建的每个句柄都携带它。
    pub fn with_plugin_ctx(mut self, plugin_ctx: PluginRunContext) -> Self {
        self.plugin_ctx = Some(plugin_ctx);
        self
    }
}

impl LoopFactory for EngineFactory {
    type Handle = EngineHandle;
    fn create(&self, input: LoopInput) -> Result<Self::Handle, LoopCreateError> {
        Ok(EngineHandle {
            input,
            engine: self.clone(),
            control: Mutex::new(Control {
                status: LoopStatus::Idle,
                sealed: false,
                abort_requested: false,
                turn_count: 0,
            }),
            plugin_ctx: self.plugin_ctx.clone(),
        })
    }
}
/// `run` 与 `abort` 共用的线性化状态，保证同一句柄最多成功执行一次。
struct Control {
    /// 瞬时状态机：Idle → Running → Interrupting → Idle。
    status: LoopStatus,
    /// 收尾后封口，拒绝再次运行，并让 abort 回答 AlreadyCompleted。
    sealed: bool,
    /// 是否发生过显式 abort，用于区分用户取消与超时或预算停止。
    abort_requested: bool,
    /// 已开启的 Turn 数，供运行中的 snapshot 读取。
    turn_count: u32,
}
/// 驱动单个 Run 的一次性句柄；收尾期间仍可从其他任务查询和取消。
pub struct EngineHandle {
    /// 本次 Run 的固定输入：五级身份、prompt、共享上下文快照和独立取消令牌；
    /// run 不再接受新参数，报告归属校验也依赖这里的标识。
    input: LoopInput,
    /// 装配好的执行环境：上下文、模型、工具服务、扩展链与预算，创建句柄时按值复制共享。
    engine: EngineFactory,
    /// 运行期共享控制面；临界区极短且不跨 await，使 run 可被并发查询和取消。
    control: Mutex<Control>,
    /// Loop 所处 Cordis 宿主的运行上下文，由工厂在创建时复制；未注入时为 `None`。
    plugin_ctx: Option<PluginRunContext>,
}

impl EngineHandle {
    /// 读取本次 Run 的宿主运行上下文；工厂未注入时返回 `None`。
    pub fn plugin_ctx(&self) -> Option<&PluginRunContext> {
        self.plugin_ctx.as_ref()
    }
}

impl LoopHandle for EngineHandle {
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
                c.abort_requested = true;
                self.input.cancellation.cancel();
                AbortResult::Accepted
            }
            _ => AbortResult::AlreadyCompleted,
        }
    }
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
        let token = self.input.cancellation.clone();
        let deadline = ctx.deadline;
        let execution = self.execute(&mut ctx);
        if let Some(deadline) = deadline {
            tokio::pin!(execution);
            tokio::select! {
                () = &mut execution => {},
                () = tokio::time::sleep_until(deadline) => {
                    token.cancel();
                    execution.await;
                }
            }
        } else {
            execution.await;
        }
        ctx.report
    }
}

impl EngineHandle {
    async fn execute(&self, ctx: &mut LoopContext) {
        self.engine.run_turns(ctx, &self.control).await;
        let explicit_abort = self.finish_cleanup(ctx).await;
        self.finish_report(ctx, explicit_abort);
        self.engine.emit_stage(
            ctx,
            LoopStage::LoopEnd {
                outcome: ctx.report.outcome.clone(),
                stop_reason: ctx.report.stop_reason.clone(),
                turn_count: ctx.report.turns.len(),
            },
        );
    }

    async fn finish_cleanup(&self, ctx: &mut LoopContext) -> bool {
        // 关闭取消受理和检查取消状态共用同一个锁。
        let (cancelled, explicit_abort) = {
            let mut control = self.control.lock().unwrap();
            ctx.stopped();
            control.sealed = true;
            let cancelled = self.input.cancellation.is_cancelled();
            if cancelled {
                control.status = LoopStatus::Interrupting;
            }
            (cancelled, control.abort_requested)
        };
        if cancelled {
            let listeners = std::mem::take(&mut ctx.cleanup);
            ctx.record_cleanup(engine::run_cleanup(&listeners, &self.input.run_id).await);
        }
        explicit_abort
    }

    fn finish_report(&self, ctx: &mut LoopContext, explicit_abort: bool) {
        let cancelled = self.input.cancellation.is_cancelled();
        ctx.report.outcome = if explicit_abort
            || (cancelled && ctx.report.stop_reason != Some(StopReason::MaxDuration))
        {
            LoopOutcome::Interrupted
        } else if ctx.fatal {
            LoopOutcome::Failed
        } else if ctx.report.stop_reason.is_some() {
            LoopOutcome::Stopped
        } else {
            LoopOutcome::Completed
        };
        // 清理已完成，此时可以交付最后一轮正文。
        if ctx.report.outcome == LoopOutcome::Completed {
            ctx.report.reply = ctx
                .history
                .last()
                .map(|turn| &turn.model_response)
                .filter(|reply| !reply.is_empty())
                .cloned();
        }
        self.control.lock().unwrap().status = LoopStatus::Idle;
    }
}
