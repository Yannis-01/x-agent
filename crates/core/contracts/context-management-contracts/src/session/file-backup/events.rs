//! file-backup 的事件契约。

/// 文件历史快照或跟踪状态发生变化时，通过 `emit` 发布 `file-history/updated`。
/// 载荷为空。
pub type FileHistoryUpdatedPayload = ();
