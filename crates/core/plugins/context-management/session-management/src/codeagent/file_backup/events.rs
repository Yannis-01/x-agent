//! file-backup 的事件发布端口。
//!
//! 业务只依赖端口，Cordis 适配层把端口映射到事件总线；测试可以直接注入记录器，避免为了断言
//! 事件而搭一套运行时。

use core_contracts::SessionId;

/// `file-history/updated` 的发布端口：文件历史真正变化时发布一次。
///
/// 发布点只有两处：编辑落库成功、回退成功。轮内检查点与恢复钩子不发布——它们与文件是否变化
/// 无关，在那里发布会让没有编辑的轮次也广播「文件历史变了」。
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
