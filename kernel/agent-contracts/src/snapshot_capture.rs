//! 可信存储在已提交事实边界生成快照的内部契约。

use std::fmt;

/// 维护、备份和正常停止可在未达到日常阈值时捕获。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapshotTrigger {
    Threshold,
    Maintenance,
    Backup,
    Shutdown,
}

/// 请求只传递捕获意图。投影、游标和摘要全部由存储从同一个事务视图推导。
#[derive(Clone, Copy, Debug)]
pub struct SnapshotCaptureRequest<'a> {
    pub session_id: &'a str,
    pub snapshot_id: &'a str,
    pub schema_version: &'a str,
    pub trigger: SnapshotTrigger,
    pub created_at: &'a str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapshotCaptureReceipt {
    pub snapshot_id: String,
    pub last_sequence: i64,
    pub schema_version: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapshotCaptureError {
    SessionNotFound,
    UnverifiedHistory,
    Busy,
    Unavailable,
}

impl fmt::Display for SnapshotCaptureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SessionNotFound => f.write_str("snapshot session is missing"),
            Self::UnverifiedHistory => f.write_str("snapshot requires a verified event history"),
            Self::Busy => f.write_str("snapshot storage is temporarily busy"),
            Self::Unavailable => f.write_str("snapshot storage is unavailable"),
        }
    }
}

impl std::error::Error for SnapshotCaptureError {}

/// 同步存储操作由应用后台线程执行。调用端持有维护许可和实例锁，存储端持有事务。
pub trait SnapshotCapture: Send + Sync {
    /// 从已提交状态捕获快照。未达到阈值、处于隔离状态或该序号已捕获时返回 None。
    fn capture(
        &self,
        request: SnapshotCaptureRequest<'_>,
    ) -> Result<Option<SnapshotCaptureReceipt>, SnapshotCaptureError>;

    /// 返回有限的有序页面。每项严格大于 after，空页面表示扫描结束。
    fn pending_sessions(&self, after: &str) -> Result<Vec<String>, SnapshotCaptureError>;

    /// 原子检查持久待办及捕获阈值。失败须保留可重试的待办。
    fn check_pending(
        &self,
        session_id: &str,
        schema_version: &str,
    ) -> Result<bool, SnapshotCaptureError>;
}
