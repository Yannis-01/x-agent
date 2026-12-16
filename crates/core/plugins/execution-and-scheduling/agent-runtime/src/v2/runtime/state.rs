//! Agent 生命周期状态机：动作校验、状态迁移与事件发射分离。
//!
//! 状态数据（[`AgentState`] / [`AgentStatus`] / [`VisibilityStatus`] /
//! [`AgentSnapshot`]）由 `agent-runtime-contracts` 定义；本模块只负责迁移规则与
//! 派生计算。对外 `status`（idle / busy / requires_action）不单独迁移，由 `refresh`
//! 按实例事实现算。
//!
//! `Pending` 的入口是 `ask` 动作（`permission.asked`，等待用户回复），出口是
//! `reply` 动作（该会话的待审批请求全部回复后回到运行）。Runtime 不聚合审批事实，
//! 只监听权限通知事件并维护等待态。

use super::*;

#[cfg(test)]
#[path = "../../../tests/unit/v2/runtime/state.rs"]
mod tests;

/// Agent 级动作。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AgentAction {
    Create,
    Run,
    /// 权限请求已发出，进入等待用户回复的 `Pending`。
    Ask,
    /// 会话内待审批请求已全部回复，回到运行。
    Reply,
    Abort,
    Dispose,
}

/// Loop 级动作。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LoopAction {
    Run,
    Abort,
    Finish,
}

/// 状态机受理的动作。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Action {
    Agent(AgentAction),
    Loop(LoopAction),
}

/// 状态迁移后发出的事件。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AgentEvent {
    /// `agent-runtime/agent.created`
    Created,
    /// `agent-runtime/agent.started`
    Started,
    /// `agent-runtime/agent.asked`
    Asked,
    /// `agent-runtime/agent.replied`
    Replied,
    /// `agent-runtime/agent.aborting`
    Aborted,
    /// `agent-runtime/agent.disposing`
    Disposing,
    /// `agent-runtime/agent.disposed`
    Disposed,
    /// `agent-runtime/loop.started`
    LoopStarted,
    /// `agent-runtime/loop.aborting`
    LoopAborted,
    /// Loop 结束自身没有事件，运行的结束由 `agent-runtime/agent.completed` 报告。
    LoopFinished,
}

impl AgentEvent {
    /// 事件名，供事件总线与日志使用。
    pub const fn name(self) -> &'static str {
        match self {
            Self::Created => "agent-runtime/agent.created",
            Self::Started => "agent-runtime/agent.started",
            Self::Asked => "agent-runtime/agent.asked",
            Self::Replied => "agent-runtime/agent.replied",
            Self::Aborted => "agent-runtime/agent.aborting",
            Self::Disposing => "agent-runtime/agent.disposing",
            Self::Disposed => "agent-runtime/agent.disposed",
            Self::LoopStarted => "agent-runtime/loop.started",
            Self::LoopAborted => "agent-runtime/loop.aborting",
            Self::LoopFinished => "agent-runtime/agent.completed",
        }
    }
}

/// 非法动作：当前状态不允许该动作。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TransitionError {
    pub status: AgentStatus,
    pub action: Action,
}

/// 一次已校验的迁移：来源、目标、Loop 目标与事件。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Step {
    pub from: AgentStatus,
    pub to: AgentStatus,
    pub loop_from: LoopStatus,
    pub loop_to: LoopStatus,
    pub event: AgentEvent,
}

/// 实例事实；与原始状态一起参与对外状态计算。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct InstanceFacts {
    /// 是否存在活动 Run（含未绑定 Loop 的 Pending 阶段）。
    pub active_run: bool,
}

/// 新实例的初始状态：`Creating`、Loop `Idle`、对外 `busy`。
pub const fn new_state() -> AgentState {
    AgentState {
        status: VisibilityStatus::Busy,
        loop_status: LoopStatus::Idle,
        agent_status: AgentStatus::Creating,
    }
}

/// 对外状态（最近一次 [`refresh`] 的结果）。
pub const fn status(state: &AgentState) -> VisibilityStatus {
    state.status
}

/// 按当前原始状态与实例事实重新计算并写回对外状态。
pub fn refresh(state: &mut AgentState, facts: InstanceFacts) -> VisibilityStatus {
    state.status = compute_status(state.agent_status, state.loop_status, facts);
    state.status
}

/// 校验动作并给出完整迁移；不修改自身。
///
/// Agent 级迁移表：
///
/// | 当前 | Create | Run | Ask | Reply | Abort | Dispose |
/// |---|---|---|---|---|---|---|
/// | Creating | Creating | Running | — | — | Aborting | Disposing |
/// | Running | — | — | Pending | — | Aborting | Disposing |
/// | Pending | — | Running | — | Running | Aborting | Disposing |
/// | Aborting | — | — | — | — | — | Disposing |
/// | Idle | — | Running | — | — | — | Disposing |
/// | Disposing | — | Running（仅 Graceful 排空） | — | — | — | — |
/// | Disposed | — | — | — | — | — | — |
///
/// Loop 级迁移表：
///
/// | 当前 | 前置条件 | Loop Run | Loop Abort | Loop Finish |
/// |---|---|---|---|---|
/// | Running | loop Idle | loop Running | — | — |
/// | Running | loop Running/Interrupting | — | loop Interrupting | loop Idle，Agent→Idle/Running |
/// | Aborting | loop Running/Interrupting | — | loop Interrupting | loop Idle，Agent→Idle/Running |
/// | Disposing | loop Running/Interrupting | — | loop Interrupting | loop Idle，Agent 保持 Disposing |
///
/// `has_pending` 只影响 Loop Finish 的 Agent 目标：有排队工作 → `Running`
/// （直接衔接下一次执行），否则 → `Idle`。
pub fn authorize(
    state: &AgentState,
    action: Action,
    has_pending: bool,
) -> Result<Step, TransitionError> {
    let step = |to, loop_to, event| Step {
        from: state.agent_status,
        to,
        loop_from: state.loop_status,
        loop_to,
        event,
    };
    match action {
        Action::Agent(AgentAction::Create) => (state.agent_status == AgentStatus::Creating)
            .then(|| {
                step(
                    AgentStatus::Creating,
                    state.loop_status,
                    AgentEvent::Created,
                )
            })
            .ok_or_else(|| reject(state, action)),
        Action::Agent(AgentAction::Run) => match state.agent_status {
            // Disposing 下允许 Graceful 排空已受理的 Run；收尾会归一回 Disposing。
            AgentStatus::Creating
            | AgentStatus::Idle
            | AgentStatus::Pending
            | AgentStatus::Disposing => Ok(step(
                AgentStatus::Running,
                state.loop_status,
                AgentEvent::Started,
            )),
            _ => Err(reject(state, action)),
        },
        Action::Agent(AgentAction::Ask) => (state.agent_status == AgentStatus::Running)
            .then(|| step(AgentStatus::Pending, state.loop_status, AgentEvent::Asked))
            .ok_or_else(|| reject(state, action)),
        Action::Agent(AgentAction::Reply) => (state.agent_status == AgentStatus::Pending)
            .then(|| step(AgentStatus::Running, state.loop_status, AgentEvent::Replied))
            .ok_or_else(|| reject(state, action)),
        Action::Agent(AgentAction::Abort) => match state.agent_status {
            AgentStatus::Creating | AgentStatus::Running | AgentStatus::Pending => Ok(step(
                AgentStatus::Aborting,
                state.loop_status,
                AgentEvent::Aborted,
            )),
            _ => Err(reject(state, action)),
        },
        Action::Agent(AgentAction::Dispose) => match state.agent_status {
            AgentStatus::Creating
            | AgentStatus::Running
            | AgentStatus::Pending
            | AgentStatus::Aborting
            | AgentStatus::Idle => Ok(step(
                AgentStatus::Disposing,
                state.loop_status,
                AgentEvent::Disposing,
            )),
            AgentStatus::Disposing | AgentStatus::Disposed => Err(reject(state, action)),
        },
        Action::Loop(LoopAction::Run) => (state.agent_status == AgentStatus::Running
            && state.loop_status == LoopStatus::Idle)
            .then(|| {
                step(
                    AgentStatus::Running,
                    LoopStatus::Running,
                    AgentEvent::LoopStarted,
                )
            })
            .ok_or_else(|| reject(state, action)),
        Action::Loop(LoopAction::Abort) => (state.loop_status == LoopStatus::Running
            && matches!(
                state.agent_status,
                AgentStatus::Running | AgentStatus::Aborting | AgentStatus::Disposing
            ))
        .then(|| {
            step(
                state.agent_status,
                LoopStatus::Interrupting,
                AgentEvent::LoopAborted,
            )
        })
        .ok_or_else(|| reject(state, action)),
        Action::Loop(LoopAction::Finish) => {
            let loop_finishing = matches!(
                state.loop_status,
                LoopStatus::Running | LoopStatus::Interrupting
            );
            let agent_finishing = matches!(
                state.agent_status,
                AgentStatus::Running | AgentStatus::Aborting | AgentStatus::Disposing
            );
            (loop_finishing && agent_finishing)
                .then(|| {
                    let to = match state.agent_status {
                        AgentStatus::Disposing => AgentStatus::Disposing,
                        // 队列里还有已受理的 Run：Agent 保持在 Running，直接衔接下一次执行。
                        _ if has_pending => AgentStatus::Running,
                        _ => AgentStatus::Idle,
                    };
                    step(to, LoopStatus::Idle, AgentEvent::LoopFinished)
                })
                .ok_or_else(|| reject(state, action))
        }
    }
}

fn reject(state: &AgentState, action: Action) -> TransitionError {
    TransitionError {
        status: state.agent_status,
        action,
    }
}

/// 应用已校验的迁移，并把对外 `status` 一并算好写入；调用方应只传入
/// [`authorize`] 的结果。
pub fn apply(state: &mut AgentState, step: Step, facts: InstanceFacts) {
    state.agent_status = step.to;
    state.loop_status = step.loop_to;
    refresh(state, facts);
}

/// 收尾完成：`Disposing → Disposed`，发 `agent-runtime/agent.disposed`；其它状态返回 `None`。
pub fn complete_dispose(state: &mut AgentState, facts: InstanceFacts) -> Option<AgentEvent> {
    if state.agent_status == AgentStatus::Disposing {
        state.agent_status = AgentStatus::Disposed;
        refresh(state, facts);
        Some(AgentEvent::Disposed)
    } else {
        None
    }
}

/// 关闭排空：把仍在运行/排队的 Agent 归一到 `Disposing`（内部迁移，不发事件）；
/// `Disposed` 保持终态。Graceful 关闭时已受理的 Run 仍允许启动，收尾前调用本函数。
pub fn enter_draining(state: &mut AgentState, facts: InstanceFacts) {
    if !matches!(
        state.agent_status,
        AgentStatus::Disposing | AgentStatus::Disposed
    ) {
        state.agent_status = AgentStatus::Disposing;
        refresh(state, facts);
    }
}

/// 内部收尾：没有可结束的 Loop 时（创建失败 / 启动前取消），按队列把 Agent
/// 落到 `Idle` 或 `Running`；`Disposing` / `Disposed` 保持不变。
pub fn complete_run(state: &mut AgentState, has_pending: bool, facts: InstanceFacts) {
    if matches!(
        state.agent_status,
        AgentStatus::Disposing | AgentStatus::Disposed
    ) {
        return;
    }
    state.agent_status = if has_pending {
        AgentStatus::Running
    } else {
        AgentStatus::Idle
    };
    state.loop_status = LoopStatus::Idle;
    refresh(state, facts);
}

/// 对外状态计算：`busy` 覆盖 `Creating / Running / Aborting / Disposing`，也覆盖
/// `Idle` 但仍有活动 Run 或 Loop 正在运行的情况；`Disposed` 恒为 `idle`。
///
/// `Pending` 表示 `ask` 已发出、`reply` 尚未到达，归为 **`requires_action`**。
pub fn compute_status(
    agent_status: AgentStatus,
    loop_status: LoopStatus,
    facts: InstanceFacts,
) -> VisibilityStatus {
    match agent_status {
        AgentStatus::Disposed => VisibilityStatus::Idle,
        AgentStatus::Pending => VisibilityStatus::RequiresAction,
        AgentStatus::Creating
        | AgentStatus::Running
        | AgentStatus::Aborting
        | AgentStatus::Disposing => VisibilityStatus::Busy,
        AgentStatus::Idle => {
            if facts.active_run || loop_status != LoopStatus::Idle {
                VisibilityStatus::Busy
            } else {
                VisibilityStatus::Idle
            }
        }
    }
}

/// Agent 级迁移的显式常量表：`(当前状态, 动作, 目标状态)`。
///
/// 与 [`authorize`] 的 match 互为校验；任何一格不在表中即非法。
pub const AGENT_TRANSITIONS: &[(AgentStatus, AgentAction, AgentStatus)] = &[
    (
        AgentStatus::Creating,
        AgentAction::Create,
        AgentStatus::Creating,
    ),
    (
        AgentStatus::Creating,
        AgentAction::Run,
        AgentStatus::Running,
    ),
    (
        AgentStatus::Creating,
        AgentAction::Abort,
        AgentStatus::Aborting,
    ),
    (
        AgentStatus::Creating,
        AgentAction::Dispose,
        AgentStatus::Disposing,
    ),
    (AgentStatus::Running, AgentAction::Ask, AgentStatus::Pending),
    (
        AgentStatus::Pending,
        AgentAction::Reply,
        AgentStatus::Running,
    ),
    (
        AgentStatus::Running,
        AgentAction::Abort,
        AgentStatus::Aborting,
    ),
    (
        AgentStatus::Running,
        AgentAction::Dispose,
        AgentStatus::Disposing,
    ),
    (AgentStatus::Pending, AgentAction::Run, AgentStatus::Running),
    (
        AgentStatus::Pending,
        AgentAction::Abort,
        AgentStatus::Aborting,
    ),
    (
        AgentStatus::Pending,
        AgentAction::Dispose,
        AgentStatus::Disposing,
    ),
    (
        AgentStatus::Aborting,
        AgentAction::Dispose,
        AgentStatus::Disposing,
    ),
    (AgentStatus::Idle, AgentAction::Run, AgentStatus::Running),
    (
        AgentStatus::Idle,
        AgentAction::Dispose,
        AgentStatus::Disposing,
    ),
    // Graceful 排空：已受理的 Run 在 Disposing 下仍可启动。
    (
        AgentStatus::Disposing,
        AgentAction::Run,
        AgentStatus::Running,
    ),
];

/// Loop 级迁移的显式常量表：`(Agent 状态, 动作, 目标 Loop 状态)`。
///
/// `LoopAction::Finish` 的目标 Agent 状态依赖队列，不在此表；前置条件见
/// [`authorize`] 的文档表。
pub const LOOP_TRANSITIONS: &[(AgentStatus, LoopAction, LoopStatus)] = &[
    (AgentStatus::Running, LoopAction::Run, LoopStatus::Running),
    (
        AgentStatus::Running,
        LoopAction::Abort,
        LoopStatus::Interrupting,
    ),
    (
        AgentStatus::Aborting,
        LoopAction::Abort,
        LoopStatus::Interrupting,
    ),
    (
        AgentStatus::Disposing,
        LoopAction::Abort,
        LoopStatus::Interrupting,
    ),
];
