//! 管理单个 Run 的执行、取消、状态查询和报告结算。

use super::{
    LoopContext, LoopEngine, LoopLifecycleStage, LoopStage, StopState,
    llm_request_invoke::{call_context, configured_model},
};
use agent_runtime_contracts::execution_and_scheduling::{
    AbortResult, CleanupReport, ErrorPhase, LoopError, LoopErrorReason, LoopInput, LoopOutcome,
    LoopReport, LoopSnapshot, LoopStatus, RunId,
};
use agent_runtime_contracts::services::execution_and_scheduling::{
    LoopHandle, LoopStatusEvent, LoopStatusNotification,
};
use cordis_plugin_sdk::PluginRunContext;
use core_runtime_services::llm::SessionModelFallback;
use std::collections::VecDeque;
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
    /// 已发生但尚未发出的状态迁移，按状态更新的先后排列。
    pending: VecDeque<(LoopStatus, LoopStatus)>,
    /// 是否有任务正在派发 `pending`；同一时刻只允许一个任务出队，保证通知顺序。
    dispatching: bool,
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
    /// 测试钩子：状态迁移已登记、通知尚未发出时调用，用来固定并发交错的时机。
    #[cfg(test)]
    transition_gate: Option<Arc<dyn Fn() + Send + Sync>>,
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
                pending: VecDeque::new(),
                dispatching: false,
            }),
            plugin_ctx,
            #[cfg(test)]
            transition_gate: None,
        }
    }

    /// 注入测试钩子，见字段 `transition_gate`。
    #[cfg(test)]
    fn with_transition_gate(mut self, gate: Arc<dyn Fn() + Send + Sync>) -> Self {
        self.transition_gate = Some(gate);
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
            Self::enqueue(&mut control, LoopStatus::Idle, LoopStatus::Running);
        }
        self.drain();
        let mut ctx = LoopContext::new(
            self.input.clone(),
            self.engine.limits.clone(),
            Arc::clone(&self.stop),
        );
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
        // 返回值是 (中止结果, 本次调用是否负责派发通知)。
        let (result, dispatch) = {
            let mut c = self.control.lock().unwrap();
            match c.status {
                LoopStatus::Interrupting => (AbortResult::AlreadyStopping, false),
                LoopStatus::Idle if !c.sealed => (AbortResult::Rejected, false),
                LoopStatus::Running if !c.sealed => {
                    c.status = LoopStatus::Interrupting;
                    // 中断是停止状态的一个来源，与其他停止原因一样登记在 StopState 里；
                    // 取消令牌同时通知正在等待的模型请求和工具调用。
                    self.stop.lock().unwrap().interrupt();
                    self.input.cancellation.cancel();
                    let dispatch =
                        Self::enqueue(&mut c, LoopStatus::Running, LoopStatus::Interrupting);
                    (AbortResult::Accepted, dispatch)
                }
                _ => (AbortResult::AlreadyCompleted, false),
            }
        };
        if dispatch {
            self.drain();
        }
        result
    }
}

impl DefaultLoopHandle {
    async fn execute(&self, ctx: &mut LoopContext) {
        self.engine.run_turns(ctx, self).await;
        self.engine
            .lifecycle_waterfall(ctx, LoopLifecycleStage::BeforeLoopEnd)
            .await;
        // 两轮之间被受理的中止没有轮次结算，在这里补写终止说明；已写过时不会重复。
        self.engine.append_interruption_notice(ctx).await;
        let running = self.finish_report(ctx);
        self.engine.emit_stage(
            ctx,
            LoopStage::LoopEnd {
                outcome: ctx.report.outcome.clone(),
                stop_reason: ctx.report.stop_reason.clone(),
                turn_count: ctx.report.turns.len(),
            },
        );
        // 句柄在结算时已回到 Idle。这条通知在 LoopEnd 之后才登记，所以排在所有已登记的
        // 迁移之后，是本次运行的最后一个循环事件。
        if Self::enqueue(&mut self.control.lock().unwrap(), running, LoopStatus::Idle) {
            self.drain();
        }
    }

    /// 登记一次状态迁移。调用方持有控制锁，并且已经更新了状态。
    /// 已有任务在派发时由它继续取出；否则把调用方标记为派发方，返回 true。
    fn enqueue(c: &mut Control, previous: LoopStatus, current: LoopStatus) -> bool {
        c.pending.push_back((previous, current));
        if c.dispatching {
            false
        } else {
            c.dispatching = true;
            true
        }
    }

    /// 按登记顺序发出待发的状态通知，队列为空时交出派发权。
    /// 监听器在控制锁之外执行；清空标记与出队共用这把锁，后来登记的迁移不会被遗漏。
    fn drain(&self) {
        loop {
            let next = {
                let mut c = self.control.lock().unwrap();
                match c.pending.pop_front() {
                    Some(next) => next,
                    None => {
                        c.dispatching = false;
                        return;
                    }
                }
            };
            self.emit_status(next.0, next.1);
        }
    }

    /// 发出一次状态变化通知。调用方保证状态已经改变；没有宿主运行上下文时不发出，
    /// 与阶段事件一致。
    fn emit_status(&self, previous: LoopStatus, current: LoopStatus) {
        let Some(plugin_ctx) = self.plugin_ctx.as_ref() else {
            return;
        };
        #[cfg(test)]
        if let Some(gate) = self.transition_gate.as_ref() {
            gate();
        }
        //后续删除start
        let _ = plugin_ctx.emit::<LoopStatusEvent>(LoopStatusNotification {
            session_id: self.input.session_id.clone(),
            run_id: self.input.run_id.clone(),
            previous,
            current,
        });
        //后续删除end
    }

    /// 结算运行报告：运行结果和停止原因都取自停止状态，然后封口句柄。
    /// 返回回到 Idle 之前的状态，供调用方在 LoopEnd 之后发出通知。
    fn finish_report(&self, ctx: &mut LoopContext) -> LoopStatus {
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
        let previous = control.status;
        control.status = LoopStatus::Idle;
        previous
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
