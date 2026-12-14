//! context-history-prune 的业务端口。
//!
//! 轮次开始前评估上下文压力，达档位时把旧工具结果投影为裁剪后的非持久化副本，经
//! `SessionApi::replace_message` 写回内存消息视图。`is_persist=false` 的副本不写转录，
//! 重放（重启/恢复）时按转录重建得到原文，因此投影只影响发给模型的消息。

use crate::BoxFuture;
use crate::SessionId;
use crate::context::context_history_prune::types::{
    CycleResetReason, CycleState, HistoryPruneResult,
};
use core_contracts::ModelRef;

/// 发送前历史裁剪的业务接口。
pub trait HistoryPruneApi: Send + Sync {
    /// 轮次开始前评估本会话的上下文压力，必要时投影裁剪旧工具结果。
    ///
    /// # 参数
    /// - `session_id`：本次轮次的会话 ID，周期状态与计量窗口按它区分。
    /// - `model`：本次轮次的模型，用于选择计量口径与有效上下文窗口。
    ///
    /// # 返回值
    /// 裁剪结果：`messages` 是投影后的消息视图，其余字段是档位与裁剪统计。估算不可用、
    /// 消息为空或没有可裁内容时返回原消息与 `stage=None`（安全降级，主流程不受影响）。
    fn on_turn_start<'a>(
        &'a self,
        session_id: &'a SessionId,
        model: &'a ModelRef,
    ) -> BoxFuture<'a, HistoryPruneResult>;

    /// 读取会话当前的裁剪周期状态。
    fn cycle_state(&self, session_id: &SessionId) -> CycleState;

    /// 无条件重置会话的裁剪周期状态，返回重置前的状态供遥测关联。
    fn reset_cycle(&self, session_id: &SessionId, reason: CycleResetReason) -> CycleState;
}
