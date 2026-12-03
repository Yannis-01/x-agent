//! session-archive 的数据结构与错误类型。

use crate::SessionId;

#[derive(Clone, Debug)]
pub struct DeleteReport {
    pub session_id: SessionId,
    pub generation: u64,
    pub transcript_removed: bool,
    pub unfinished_resources: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct CleanupResult {
    pub messages: u32,
    pub errors: u32,
}

#[derive(Clone, Debug)]
pub enum ArchiveError {
    InvalidSessionId,
    NotFound,
    Persistence(String),
}
