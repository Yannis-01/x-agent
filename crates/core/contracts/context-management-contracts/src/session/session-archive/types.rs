//! session-archive 的数据结构与错误类型。

use crate::SessionId;

/// 删除报告。`generation` 是被删除会话的运行代次，`unfinished_resources` 是超时后仍未收尾的
/// 资源清单。
#[derive(Clone, Debug)]
pub struct DeleteReport {
    pub session_id: SessionId,
    pub generation: u64,
    pub transcript_removed: bool,
    pub unfinished_resources: Vec<String>,
}

/// 清理结果：`messages` 是已清理的条目数，`errors` 是清理失败的条目数。
#[derive(Clone, Debug, Default)]
pub struct CleanupResult {
    pub messages: u32,
    pub errors: u32,
}

/// 归档与删除的错误。
#[derive(Clone, Debug)]
pub enum ArchiveError {
    /// 会话 ID 不是 UUID 形状；不触碰存储。
    InvalidSessionId,
    /// 会话不存在。
    NotFound,
    /// 持久化失败，附带原因。
    Persistence(String),
}
