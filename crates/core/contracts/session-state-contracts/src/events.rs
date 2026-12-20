//! 排队事件保留原有读侧协议，调度与状态事实仅在进程内传递。
use crate::{PluginId, SessionStatus, WorkId, WorkKind};
use agent_runtime_contracts::services::execution_and_scheduling::events::EventEnvelope;
use cordis_plugin_sdk::Event;
use core_contracts::SessionId;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionWorkReadyEvent {
    /// 候选所属会话。
    pub session_id: SessionId,
    /// 当前可领取前缀的首项。
    pub head: WorkId,
    /// 负责执行的插件。
    pub owner: PluginId,
    /// 任务类型。
    pub kind: WorkKind,
}

impl Event for SessionWorkReadyEvent {
    const NAME: &'static str = "session-state/work.ready";
    type Args = Self;
    type Output = ();
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionStatusChangedEvent {
    /// 状态变化的会话。
    pub session_id: SessionId,
    /// 迁移前的状态。
    pub previous: SessionStatus,
    /// 迁移后的状态。
    pub current: SessionStatus,
}

impl Event for SessionStatusChangedEvent {
    const NAME: &'static str = "session-state/status.changed";
    type Args = Self;
    type Output = ();
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct QueuedInput {
    /// 稳定提交编号。
    pub submission_id: String,
    /// 对客户可见的展示文本。
    pub text: String,
    /// 受理时间，Unix 毫秒。
    pub queued_at_ms: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct QueueSnapshot {
    /// 目标会话。
    pub session_id: String,
    /// 当前完整等待区。
    pub queue: Vec<QueuedInput>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct QueueConsumed {
    /// 目标会话。
    pub session_id: String,
    /// 已确认的客户输入或首次就绪的命令。
    pub items: Vec<QueuedInput>,
}

pub struct QueueSnapshotEvent;

impl Event for QueueSnapshotEvent {
    const NAME: &'static str = "agent-runtime/queue.snapshot";
    type Args = EventEnvelope<QueueSnapshot>;
    type Output = ();
}

pub struct QueueConsumedEvent;

impl Event for QueueConsumedEvent {
    const NAME: &'static str = "agent-runtime/queue.consumed";
    type Args = EventEnvelope<QueueConsumed>;
    type Output = ();
}

/// Session State 发起、Runtime 监听的同步撤销事件。
pub struct WorkCancelWaterfall;

impl Event for WorkCancelWaterfall {
    /// 事件名归属 Session State。
    const NAME: &'static str = "session-state/work.cancel";
    type Args = WorkCancelRequest;
    type Output = WorkCancelDecision;
}

/// 撤销请求要执行的动作。
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum WorkCancelAction {
    /// Runtime 移除本地尚未确认进入模型上下文的资源。
    CancelUnconfirmed,
    /// Runtime 结算已被 State 删除的等待者。
    SettleRemoved,
}

/// State 向 Runtime 发出的撤销请求。
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct WorkCancelRequest {
    /// 目标会话。
    pub session_id: SessionId,
    /// 工作标识。
    pub work_id: String,
    /// 发起撤销的主体。
    pub principal: String,
    /// 请求 Runtime 执行的动作。
    pub action: WorkCancelAction,
}

/// Runtime 对撤销请求的同步判定。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkCancelDecision {
    /// Runtime 已移除本地未确认资源。
    Removed,
    /// 工作已经确认进入模型上下文。
    Consumed,
    /// Runtime 没有该工作项的本地资源。
    NotFound,
    /// State 已删除的 Prompt 等待者已经结算；重复结算保持幂等。
    Settled,
}
