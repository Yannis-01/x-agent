//! Run 的结束权随首项从活动槽转交给 worker；Turn 的结束权只留在本轮 future 中。
use agent_observation::{Context, Incoming};
use agent_runtime_contracts::execution_and_scheduling::LoopOutcome;

pub(super) struct Observation {
    context: Context,
    outcome: &'static str,
}

impl Observation {
    pub(super) fn run(session: &str, run: &str, incoming: Option<Incoming>) -> Option<Self> {
        agent_observation::begin_run_with_parent(session, run, incoming);
        let root = agent_observation::run_root(session, run)?;
        Some(Self::start(root))
    }

    pub(super) fn turn(session: &str, run: &str, turn: &str) -> Option<Self> {
        // begin_turn 会隐式创建 Run。独立 Loop、注册表满或作用域断开时不能补造父级。
        let active = agent_observation::current_context()?;
        let root = agent_observation::run_root(session, run)?;
        if active.span_id() != root.span_id() || active.trace_id() != root.trace_id() {
            return None;
        }
        agent_observation::begin_turn(session, run, turn);
        agent_observation::for_run(session, run)
            .filter(|ctx| {
                ctx.turn_id() == Some(turn) && ctx.parent_span_id() == Some(root.span_id())
            })
            .map(Self::start)
    }

    fn start(context: Context) -> Self {
        let observation = Self {
            context,
            outcome: "interrupted",
        };
        // SDK 仅为已消费委派关系的 Run 设置 agent_id，并已记录其 started。
        let ctx = &observation.context;
        if ctx.turn_id().is_some() || ctx.agent_id().is_none() {
            ctx.record_start();
        }
        observation
    }

    pub(super) fn context(&self) -> Context {
        self.context.clone()
    }

    /// 消费结束权。未走到裁决或结算的任务由 Drop 按取消或异常收口。
    pub(super) fn finish(mut self, outcome: &'static str) {
        self.outcome = outcome;
    }
}

impl Drop for Observation {
    fn drop(&mut self) {
        let ctx = &self.context;
        let (Some(session), Some(run)) = (ctx.session_id(), ctx.operation_id()) else {
            return;
        };
        let outcome = if std::thread::panicking() {
            "failed"
        } else {
            self.outcome
        };
        match ctx.turn_id() {
            Some(turn) => agent_observation::finish_turn(session, run, turn, outcome),
            None => agent_observation::finish_run(session, run, outcome),
        }
    }
}

pub(super) fn outcome_name(outcome: &LoopOutcome) -> &'static str {
    match outcome {
        LoopOutcome::Completed => "completed",
        LoopOutcome::Stopped => "stopped",
        LoopOutcome::Interrupted => "interrupted",
        LoopOutcome::Failed => "failed",
    }
}

#[cfg(test)]
#[path = "../../tests/unit/v2/observation.rs"]
mod tests;
