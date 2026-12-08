//! session-revert 的数据结构与错误类型。

use crate::CheckpointId;
use crate::SessionId;
use crate::session::MessageId;
use crate::session::file_backup::DiffStats;
use crate::session::session::SessionResponse;
use serde::{Deserialize, Serialize};

/// 回退操作类型；内部层缺省视为 [`RevertOperation::Both`]。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RevertOperation {
    /// 同时回退会话视图与工作区文件。
    #[default]
    Both,
    /// 只回退工作区文件。
    Code,
    /// 只回退会话视图。
    Conversation,
    /// 转压缩管线（区间压缩），不执行本编排。
    Summarize,
    /// 转压缩管线并指定压缩上界。
    SummarizeUpTo,
}

/// 回退参数。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SessionRevertParams {
    pub session_id: SessionId,
    pub message_id: MessageId,
    pub part_id: Option<CheckpointId>,
    /// 回退操作类型；`None` 视为 [`RevertOperation::Both`]。
    pub operation: Option<RevertOperation>,
}

impl SessionRevertParams {
    /// 取生效的操作类型：缺省为 `Both`。
    pub fn effective_operation(&self) -> RevertOperation {
        self.operation.unwrap_or_default()
    }
}

/// 回退详情。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RevertInfo {
    pub message_id: MessageId,
    pub operation: RevertOperation,
    pub diff: Option<DiffStats>,
    pub removed_message_ids: Vec<MessageId>,
}

/// 回退结果：回退后的会话响应与回退详情。
#[derive(Clone, Debug)]
pub struct RevertResult {
    pub session: SessionResponse,
    pub revert: RevertInfo,
}

/// 两阶段 revert 标记：boundary 已追加、内存视图尚未截断。
#[derive(Clone, Debug)]
pub struct PendingRevert {
    pub message_id: MessageId,
    pub part_id: Option<CheckpointId>,
}

/// 轮内检查点请求：由 engine Stop hook 触发，经 CheckpointManager 串行化与门控后转发。
#[derive(Clone, Debug)]
pub struct CheckpointRequest {
    pub session_id: SessionId,
    pub message_id: MessageId,
    pub reason: String,
    pub label: Option<String>,
    pub cut_message_id: Option<MessageId>,
    pub step_id: Option<String>,
}

/// 回退操作错误。
#[derive(Clone, Debug)]
pub enum RevertError {
    /// 目标消息不存在。
    NotFound(String),
    /// 会话正忙，回退被短路。
    Busy(String),
    /// 转录写入或截断失败。
    Write(String),
    /// 文件 I/O 失败。
    Io(String),
    /// 其他内部失败。
    Internal(String),
}
