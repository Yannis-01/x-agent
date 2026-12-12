//! file-backup 的事件载荷。
//!
//! `file-history/updated` 由 file-backup 发布，载荷带会话 ID，供 SSE 映射到
//! `file_history.updated`；文件编辑不再新增事件：file-backup 订阅工具完成事件并建立变更记录。

use crate::SessionId;

/// `file-history/updated` 的载荷：会话 ID（历史版本曾带全量状态副本，导致事件膨胀）。
#[derive(Clone, Debug)]
pub struct FileHistoryUpdatedPayload {
    /// 文件历史发生变化的会话。
    pub session_id: SessionId,
}
