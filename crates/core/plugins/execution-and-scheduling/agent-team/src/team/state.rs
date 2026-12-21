//! 成员状态机的纯迁移表：迁移只由外部动作/事件触发，落地写入由调用方负责。
//!
//! 本模块不读档案、不写名册、不发事件；它只回答"当前状态遇到这个触发后应该是什么状态"。
//! 收尾、关闭接受与后台对账都先查这张表，再决定是否写名册与发事件。

use agent_team_contracts::team::MemberStatus;

/// 驱动成员状态变化的外部动作/事件。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum MemberTrigger {
    /// 成员被派生受理。
    Spawned,
    /// 新的一轮被受理（含唤醒）。
    RoundStarted,
    /// 一轮结算完成。
    RoundSettled,
    /// 收到关闭请求。
    CloseRequested,
    /// 成员拒绝关闭。
    CloseRejected,
    /// 成员接受关闭并完成收尾。
    CloseAccepted,
    /// 被强制终止、失联或崩溃收场。
    Terminated,
    /// 团队解散级联终止。
    Disbanded,
    /// 重启对账发现进程内实例已不在。
    OfflineRecovered,
}

/// 一次迁移的结果。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Transition {
    /// 下一状态；`None` 表示移出名册。
    pub next: Option<MemberStatus>,
    /// 是否真的改变了状态；幂等重复触发为 `false`。
    pub changed: bool,
}

impl Transition {
    /// 构造一次"不变"的迁移。
    fn unchanged(current: Option<MemberStatus>) -> Self {
        Self {
            next: current,
            changed: false,
        }
    }

    /// 构造一次变更。
    fn to(next: Option<MemberStatus>) -> Self {
        Self {
            next,
            changed: true,
        }
    }
}

/// 按当前状态与触发计算下一状态。
///
/// 未列出的组合按幂等处理：保持当前状态、`changed = false`。调用方不应依赖"非法迁移报错"，
/// 而应依赖这张表只允许明确列出的迁移。
pub(crate) fn transition(current: Option<MemberStatus>, trigger: MemberTrigger) -> Transition {
    use MemberStatus::{Idle, Running, ShutdownRequested};
    match (current, trigger) {
        (None, MemberTrigger::Spawned) => Transition::to(Some(Running)),
        (Some(Running), MemberTrigger::RoundStarted) => Transition::unchanged(current),
        (Some(Running), MemberTrigger::RoundSettled) => Transition::to(Some(Idle)),
        (Some(Idle), MemberTrigger::RoundStarted) => Transition::to(Some(Running)),
        (Some(Running | Idle), MemberTrigger::CloseRequested) => {
            Transition::to(Some(ShutdownRequested))
        }
        (Some(ShutdownRequested), MemberTrigger::CloseRequested) => Transition::unchanged(current),
        (Some(ShutdownRequested), MemberTrigger::CloseRejected) => Transition::to(Some(Running)),
        (Some(ShutdownRequested), MemberTrigger::CloseAccepted) => Transition::to(None),
        (Some(_), MemberTrigger::Terminated | MemberTrigger::Disbanded) => Transition::to(None),
        (Some(Running | ShutdownRequested), MemberTrigger::OfflineRecovered) => {
            Transition::to(Some(Idle))
        }
        _ => Transition::unchanged(current),
    }
}

#[cfg(test)]
#[path = "../../tests/unit/team/state/tests.rs"]
mod tests;
