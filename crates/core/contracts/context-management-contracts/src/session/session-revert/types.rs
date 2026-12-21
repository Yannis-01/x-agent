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
    /// 目标会话 ID。
    pub session_id: SessionId,
    /// 回退目标消息 ID。
    pub message_id: MessageId,
    /// 轮内检查点 ID；`None` 表示整条消息回退。
    pub part_id: Option<CheckpointId>,
    /// 回退操作类型；`None` 视为 [`RevertOperation::Both`]。
    pub operation: Option<RevertOperation>,
    /// summarize 操作的补充指令；其他操作忽略。
    pub feedback: Option<String>,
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
    /// 回退目标消息 ID。
    pub message_id: MessageId,
    /// 生效的回退操作类型。
    pub operation: RevertOperation,
    /// 文件回退的 diff 汇总。
    pub diff: Option<DiffStats>,
    /// 被移除的消息 ID 列表。
    pub removed_message_ids: Vec<MessageId>,
}

/// 回退结果：回退后的会话响应与回退详情。
#[derive(Clone, Debug)]
pub struct RevertResult {
    /// 回退后的会话响应。
    pub session: SessionResponse,
    /// 回退详情。
    pub revert: RevertInfo,
}

/// 两阶段 revert 标记：boundary 已追加、内存视图尚未截断。
#[derive(Clone, Debug)]
pub struct PendingRevert {
    /// 回退目标消息 ID。
    pub message_id: MessageId,
    /// 轮内检查点 ID。
    pub part_id: Option<CheckpointId>,
}

/// 轮内检查点请求：由 engine Stop hook 触发，经 CheckpointManager 串行化与门控后转发。
#[derive(Clone, Debug)]
pub struct CheckpointRequest {
    /// 目标会话 ID。
    pub session_id: SessionId,
    /// 检查点所在消息 ID。
    pub message_id: MessageId,
    /// 检查点原因。
    pub reason: String,
    /// 检查点展示标签。
    pub label: Option<String>,
    /// 会话截断位置的消息 ID。
    pub cut_message_id: Option<MessageId>,
    /// 触发检查点的步骤 ID。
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
