//! 管理单个 Run 的执行、取消、状态查询和报告结算。
//!
//! 句柄只维护自己的瞬时状态，不发布事件：Agent 和 Loop 的状态变化由实例状态机通知。

use super::{
    LoopContext, LoopEngine, LoopLifecycleStage, LoopStage, StopState,
    llm_request_invoke::{call_context, configured_model},
};
use agent_runtime_contracts::execution_and_scheduling::{
    AbortResult, CleanupReport, ErrorPhase, LoopError, LoopErrorReason, LoopInput, LoopOutcome,
    LoopReport, LoopSnapshot, LoopStatus, RunId,
};
use agent_runtime_contracts::services::execution_and_scheduling::LoopHandle;
use cordis_plugin_sdk::PluginRunContext;
use core_runtime_services::llm::SessionModelFallback;
use std::sync::{Arc, Mutex};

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
    /// 本次运行的停止状态；与运行中的上下文共享，abort 在运行任务之外登记中断。
    stop: Arc<Mutex<StopState>>,
    /// 运行期共享控制面；临界区极短且不跨 await，使 run 可被并发查询和取消。
    control: Mutex<Control>,
    /// Loop 所处 Cordis 宿主的运行上下文，由工厂在创建时复制；未注入时为 `None`。
    plugin_ctx: Option<PluginRunContext>,
    // 句柄继承业务所有者已建立的会话绑定，供每轮派生公开事件 Scope。
    session_event_scope: Option<core_runtime_services::event_scopes::EventScopeBinding>,
}

impl DefaultLoopHandle {
    /// 绑定本次运行的输入和引擎，并新建一份停止状态。
    pub(super) fn new(input: LoopInput, engine: LoopEngine) -> Self {
        let plugin_ctx = engine.plugin_ctx.clone();
        Self {
            input,
            engine,
            stop: Arc::new(Mutex::new(StopState::new())),
            control: Mutex::new(Control {
                status: LoopStatus::Idle,
                sealed: false,
                turn_count: 0,
            }),
            plugin_ctx,
            session_event_scope: None,
        }
    }

    pub(super) fn with_event_scope(
        mut self,
        scope: Option<core_runtime_services::event_scopes::EventScopeBinding>,
    ) -> Self {
        self.session_event_scope = scope;
        self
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
                let mut r = empty_report(&self.input);
                r.outcome = LoopOutcome::Failed;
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
        let mut ctx = LoopContext::new(
            self.input.clone(),
            self.engine.limits.clone(),
            Arc::clone(&self.stop),
        );
        ctx.session_event_scope = self.session_event_scope.clone();
        let fallback = configured_model(&self.input).map_or(
            SessionModelFallback::Initial,
            SessionModelFallback::Selected,
        );
        fallback
            .scope(&call_context(&self.input), self.execute(&mut ctx))
            .await;
        tracing::debug!(
            target: super::LOG_TARGET,
            report = ?ctx.report,
            "loop_finished"
        );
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
                // 状态改写与中断登记在同一把控制锁内完成；状态变化由实例状态机通知。
                c.status = LoopStatus::Interrupting;
                // 中断是停止状态的一个来源，与其他停止原因一样登记在 StopState 里；
                // 取消令牌同时通知正在等待的模型请求和工具调用。
                self.stop.lock().unwrap().interrupt();
                self.input.cancellation.cancel();
                AbortResult::Accepted
            }
            _ => AbortResult::AlreadyCompleted,
        }
    }
}

impl DefaultLoopHandle {
    async fn execute(&self, ctx: &mut LoopContext) {
        let agent = &ctx.input.agent_context;
        let subagent_id = agent
            .parent_agent_id
            .as_ref()
            .map(|_| agent.agent_id.to_string());
        core_runtime_services::llm::with_model_call_subagent(
            subagent_id,
            self.engine.run_turns(ctx, self),
        )
        .await;
        self.engine
            .lifecycle_waterfall(ctx, LoopLifecycleStage::BeforeLoopEnd)
            .await;
        // 两轮之间被受理的中止没有轮次结算，在这里补写终止说明；已写过时不会重复。
        self.engine.append_interruption_notice(ctx).await;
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

    /// 结算运行报告：运行结果和停止原因都取自停止状态，然后封口句柄并回到 Idle。
    fn finish_report(&self, ctx: &mut LoopContext) {
        // 取消请求和 Run 结算共用控制锁。
        let mut control = self.control.lock().unwrap();
        control.sealed = true;
        let state = ctx.stop.lock().unwrap();
        ctx.report.outcome = state.outcome();
        ctx.report.stop_reason = state.stop_reason().cloned();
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

/// 构造一个只有身份信息、尚未结算的报告。
fn empty_report(input: &LoopInput) -> LoopReport {
    let mut report = LoopReport::completed(
        input.runtime_id.clone(),
        input.session_id.clone(),
        input.agent_instance_id.clone(),
        input.submission_id.clone(),
        input.run_id.clone(),
    );
    report.cleanup = CleanupReport::default();
    report
}
