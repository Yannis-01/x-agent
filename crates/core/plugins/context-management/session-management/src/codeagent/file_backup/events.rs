//! file-backup 的事件发布端口。
//!
//! 业务只依赖端口，Cordis 适配层把端口映射到事件总线；测试可以直接注入记录器，避免为了断言
//! 事件而搭一套运行时。

use core_contracts::SessionId;

/// `file-history/updated` 的发布端口：快照或跟踪状态发生变化时发布一次。
pub trait FileBackupEvents: Send + Sync {
    /// 发布 `file-history/updated`，载荷带发生变化的会话 ID。
    fn history_updated(&self, session_id: &SessionId);
}

/// 不发布事件的实现：无事件总线（单测、CLI 一次性回退）时使用。
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopFileBackupEvents;

impl FileBackupEvents for NoopFileBackupEvents {
    fn history_updated(&self, _session_id: &SessionId) {}
}
