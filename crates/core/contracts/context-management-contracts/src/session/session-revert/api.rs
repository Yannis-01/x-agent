//! session-revert 的业务 trait 接口。

use crate::BoxFuture;
use crate::SessionId;
use crate::session::session_revert::{
    CheckpointRequest, PendingRevert, RevertError, RevertResult, SessionRevertParams,
};

/// 会话回退：检查点选择、文件恢复编排、回退边界提交。
///
/// 文件回退经 session-history 的 `revert_effects` 编排（file-backup 为已注册变更服务执行回滚），
/// 边界写入经 transcript 承接；session-revert 自身不直接相邻 file-backup。
pub trait SessionRevertApi: Send + Sync {
    /// 回退会话（两阶段设计：标记 + boundary 追加，下轮 prompt 执行截断）。
    /// # 参数
    /// - `params`：回退参数；`operation` 缺省视为 `Both`。
    /// # 返回值
    /// 回退结果；目标消息不存在返回 `NotFound`，会话忙碌返回 `Busy`，其他失败返回相应错误。
    fn revert_session<'a>(
        &'a self,
        params: SessionRevertParams,
    ) -> BoxFuture<'a, Result<RevertResult, RevertError>>;

    /// 轮内检查点入口（engine Stop hook 触发）：负责串行化、压缩期门控与截断点解析后，
    /// 转发 session-history 的 `record_checkpoint` 分发各变更服务执行快照收敛。
    /// # 参数
    /// - `request`：检查点请求，含消息 ID、原因、标签、截断消息 ID 与步骤 ID。
    /// # 返回值
    /// 成功返回 `Ok(())`；快照落盘等失败返回相应错误，调用方按 warn 降级消费、不中断引擎流程。
    fn checkpoint<'a>(
        &'a self,
        request: CheckpointRequest,
    ) -> BoxFuture<'a, Result<(), RevertError>>;

    /// 切换压缩期标记：为真期间跳过非 `user_message` 检查点（防读到半替换消息数组）。
    fn set_compact_in_progress(&self, in_progress: bool);

    /// 查询两阶段 revert 标记；`None` 表示没有进行中的回退。
    fn pending_revert(&self, session_id: &SessionId) -> Option<PendingRevert>;
}
