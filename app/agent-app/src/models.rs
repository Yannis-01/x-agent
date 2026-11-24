//! 应用层公开模型和队列容量约束。

use agent_contracts::{SessionId, TurnId, TurnState};

/// 单个 Session 允许接纳的活动 Turn 加排队 Turn 总数上限。
pub const SESSION_QUEUE_LIMIT: usize = 8;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TurnSnapshot {
    pub turn_id: TurnId,
    pub session_id: SessionId,
    pub state: TurnState,
    pub state_version: i64,
}

/// 应用层计算的状态和版本迁移，存储层据此进行原子比较和更新。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TurnTransition {
    pub before: TurnSnapshot,
    pub after: TurnSnapshot,
}
