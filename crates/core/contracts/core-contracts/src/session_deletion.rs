//! 二次确认式删除的可信业务命令。文件和备份护栏属于存储实现。

use std::{error::Error, fmt};

#[derive(Clone, Copy)]
pub struct SessionDeletion<'a> {
    pub session_id: &'a str,
    pub owner_id: &'a str,
    pub expected_version: i64,
    pub request_id: &'a str,
    pub idempotency_key: &'a str,
}

pub struct SessionDeletionPreview {
    pub state_version: i64,
    pub expires_at_unix_seconds: i64,
}

pub struct SessionDeletionReceipt {
    pub state_version: i64,
    pub replayed: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SessionDeletionError {
    NotFound,
    Conflict,
    Unavailable,
}

impl fmt::Display for SessionDeletionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::NotFound => "session not found",
            Self::Conflict => "deletion confirmation, version or content conflicts",
            Self::Unavailable => "session deletion is unavailable",
        })
    }
}

impl Error for SessionDeletionError {}

/// 可在应用锁内执行的一次性提交。该步骤重新验证当前状态和证明。
pub type SessionDeletionCommit<'a> =
    Box<dyn FnOnce() -> Result<SessionDeletionReceipt, SessionDeletionError> + Send + 'a>;

pub trait SessionDeletionStore: Send + Sync {
    /// 核对主体和当前视图，生成短期挑战。仅保存随机凭据的摘要。
    fn preview(
        &self,
        command: SessionDeletion<'_>,
        token_digest: [u8; 32],
    ) -> Result<SessionDeletionPreview, SessionDeletionError>;

    /// 在应用锁外准备证据。提交必须原子消耗挑战、发布删除结果和可重放回执，
    /// 并在返回成功前确保备份恢复无法重新引入已删除的 Session。
    fn stage_confirmation<'a>(
        &'a self,
        command: SessionDeletion<'a>,
        token_digest: [u8; 32],
    ) -> Result<SessionDeletionCommit<'a>, SessionDeletionError>;
}
