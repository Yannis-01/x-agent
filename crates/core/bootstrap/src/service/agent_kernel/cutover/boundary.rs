//! 切流边界接缝（PR-8 后半，adapters_and_migration.md 8.2 第 1/4/6 步、8.3）。
//!
//! `LegacyBoundary` 是协调器对 v2 旧写入口的唯一受控接缝：停止新接纳、撤销写
//! 入口、回滚恢复与只读盘点都经此进入。实现必须提供**真实门禁**：关闭后旧写
//! 入口实际拒绝写入，不得仅以配置注释或名称替换声明停用（8.2 第 6 步）。
//!
//! 安全约定：
//! - `probe_write` 是一次受控条件写探测：被拒绝时不得产生任何业务副作用；
//!   若意外被接受，计为一次真实旧侧写入，协调器按安全失败处理并停止切流。
//! - `mark_kernel_owned` 登记已切流 Turn：回滚恢复新边界接纳后，这些 Turn
//!   的旧侧写探测仍必须拒绝（8.3：旧 Loop 不因回滚恢复同一 Turn 写权限）。
//! - `inflight` 只读盘点已接纳 Run／未收束跨门调用／在途审批，不驱动执行。
//!
//! 生产接线（session-controller 路由守卫＋v2 Runtime 收敛）待切流裁决；本 PR
//! 交付机制与测试夹具实现，不在生产启用。

use core_contracts::{SessionId, TurnId};
use futures_util::future::BoxFuture;
use serde::Serialize;

use super::CutoverError;

/// 旧写入口门禁状态（只读观测）。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WriteEntryState {
    /// 仍接纳旧侧写入（v2 权威）。
    Open,
    /// 已停止新 Run／新门（排水中），写入被拒绝。
    Closed,
    /// 已撤销写入口（切流后），写入被拒绝且不可经回滚恢复同一 Turn 写权。
    Retired,
}

/// 一次受控写探测的结论。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WriteProbe {
    /// 旧写入口拒绝写入（无业务副作用）。
    Rejected,
    /// 旧写入口接受了写入（切流后出现即安全失败）。
    Accepted,
}

/// 旧侧在途工作只读盘点（8.2 第 1 步）。
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
pub struct LegacyInflight {
    /// 仍在执行的已接纳 Run 标识。
    pub active_runs: Vec<String>,
    /// 已跨门但尚无真实回执、也未收束为 OutcomeUnknown 的调用标识。
    pub crossed_gate_unresolved: Vec<String>,
    /// 在途审批标识（待 resolve 续接，不伪造终态）。
    pub pending_approvals: Vec<String>,
}

/// v2 旧写入口的受控边界接缝。协调器不直接触碰 v2 内部状态。
pub trait LegacyBoundary: Send + Sync {
    /// 停止该会话的新 Run／新执行门（真实门禁关闭）。
    fn close_new_work<'a>(
        &'a self,
        session: &'a SessionId,
    ) -> BoxFuture<'a, Result<(), CutoverError>>;

    /// 撤销旧写入口（切流后旧代写入必须拒绝）。
    fn retire_write_entry<'a>(
        &'a self,
        session: &'a SessionId,
    ) -> BoxFuture<'a, Result<(), CutoverError>>;

    /// 回滚：恢复**全新且边界独立**任务的接纳；不恢复已切流 Turn 的写权限。
    fn reopen_new_work<'a>(
        &'a self,
        session: &'a SessionId,
    ) -> BoxFuture<'a, Result<(), CutoverError>>;

    /// 只读观测旧写入口门禁状态。
    fn write_entry<'a>(
        &'a self,
        session: &'a SessionId,
    ) -> BoxFuture<'a, Result<WriteEntryState, CutoverError>>;

    /// 受控条件写探测：拒绝时无业务副作用；接受即一次真实旧侧写入。
    fn probe_write<'a>(
        &'a self,
        session: &'a SessionId,
        turn: &'a TurnId,
    ) -> BoxFuture<'a, Result<WriteProbe, CutoverError>>;

    /// 登记已切流 Turn：回滚后这些 Turn 的旧侧写探测仍必须拒绝。
    fn mark_kernel_owned<'a>(
        &'a self,
        session: &'a SessionId,
        turns: &'a [TurnId],
    ) -> BoxFuture<'a, Result<(), CutoverError>>;

    /// 只读盘点在途工作。
    fn inflight<'a>(
        &'a self,
        session: &'a SessionId,
    ) -> BoxFuture<'a, Result<LegacyInflight, CutoverError>>;
}
