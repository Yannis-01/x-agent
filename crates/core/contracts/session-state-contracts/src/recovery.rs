//! 队列与恢复日志之间的同步边界。存储实现由宿主提供。
use crate::StateResult;
use cordis_plugin_sdk::Service;
use core_contracts::SessionId;
use std::sync::Arc;

tokio::task_local! {
    /// 仅在同步写入受理日志时标明该输入来自统一队列。
    static QUEUED_INPUT: bool;
}

/// 在本次同步受理调用中附带来源，保留原请求用于恢复校验。
pub fn with_queue_admission<T>(internal: bool, admit: impl FnOnce() -> T) -> T {
    QUEUED_INPUT.sync_scope(internal, admit)
}

/// 返回排队来源。未使用队列的旧调用不设置标记。
pub fn queue_admission() -> Option<bool> {
    QUEUED_INPUT.try_with(|internal| *internal).ok()
}

/// 队列只记录恢复所需的命令事实，不持久化业务正文。
pub trait QueueRecoveryApi: Send + Sync {
    /// 宿主启动时找出无法安全确定顺序或执行结果的会话。
    fn blocked_sessions(&self) -> StateResult<Vec<SessionId>>;
    /// 在命令可见前登记阻挡标记。
    fn register_command(&self, sid: &SessionId, id: &str, intent: &str) -> StateResult<()>;
    /// 将一次领取与实际压缩操作关联。
    fn start_command(&self, sid: &SessionId, id: &str, operation: &str) -> StateResult<()>;
    /// 安全结束或撤销后移除指定命令的阻挡标记。
    fn finish_command(&self, sid: &SessionId, id: &str) -> StateResult<()>;
}

/// 宿主启用恢复时提供的队列日志服务。
pub struct QueueRecoveryService(
    /// 与本代 AgentRecoveryService 共用事务日志的实现。
    pub Arc<dyn QueueRecoveryApi>,
);

impl Service for QueueRecoveryService {
    const NAME: &'static str = "session_state.recovery";
}
