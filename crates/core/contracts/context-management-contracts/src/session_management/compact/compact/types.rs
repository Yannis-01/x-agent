//! compact 的数据结构与错误类型。

use crate::CancellationToken;
use crate::session_management::session::{Message, MessageId, MessageRevision};
use crate::session_management::transcript::OperationId;
use core_contracts::ModelRef;
use std::time::Instant;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompactTrigger {
    Manual,
    Auto,
    Reactive,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompactDirection {
    UpTo,
    From,
}

#[derive(Clone, Debug)]
pub struct CompactionResult {
    pub boundary_marker: Message,
    pub summary_messages: Vec<Message>,
    pub attachments: Vec<Message>,
    pub hook_results: Vec<Message>,
    /// 结果覆盖到的最后一条消息：提交时只替换请求区间内到它为止的消息，其后的消息原样保留。
    /// 为空时替换整个请求区间。
    pub replace_until: Option<MessageId>,
    pub pre_compact_token_count: u64,
    pub post_compact_token_count: u64,
    pub true_post_compact_token_count: u64,
    pub trigger: CompactTrigger,
    pub messages_summarized: u32,
    pub direction: Option<CompactDirection>,
    pub raw_summary: String,
}

/// 压缩提交成功后的回执：新修订与本次压缩的操作 ID。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompactionCommitted {
    pub revision: MessageRevision,
    pub operation_id: OperationId,
    /// 本次压缩生成的摘要正文，供结束事件与 SSE 一次性增量使用。
    pub summary_text: String,
    /// 本次压缩的触发来源，供边界事件的 `trigger` 使用。
    pub trigger: CompactTrigger,
    /// 压缩前的上下文 token 数。
    pub pre_tokens: u64,
    /// 本次被压缩的消息条数。
    pub messages_summarized: u32,
    /// 压缩边界之后是否仍保留了未压缩的消息段。
    pub preserved_segment: bool,
}

/// 压缩请求未能提交的终态，均携带操作 ID 供关联开始与增量事件。
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CompactionFailure {
    /// 提交前收到取消信号，未写入新的压缩边界。
    #[error("compaction aborted")]
    Aborted { operation_id: OperationId },
    /// 引擎错误、提交前校验不通过或修订仲裁重试后仍冲突。
    #[error("compaction failed: {error}")]
    Failed {
        error: String,
        operation_id: OperationId,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CompactError {
    Aborted,
    DeadlineExceeded,
    NotEnoughMessages,
    PromptTooLong,
    Engine(String),
    /// 已有引擎注册，重复注册被拒绝。
    EngineAlreadyRegistered,
    RevisionConflict,
    ValidationFailed(String),
}

pub struct CompactRequest {
    /// 调用方生成的压缩操作 ID；开始/增量/结束事件与写入的边界、摘要共用它。
    pub operation_id: OperationId,
    pub trigger: CompactTrigger,
    pub custom_instructions: Option<String>,
    pub message_id: Option<MessageId>,
    pub direction: Option<CompactDirection>,
    /// 本次压缩使用的模型：上下文视图与摘要生成按它组装（此前由调用方留空）。
    pub model: ModelRef,
    pub deadline: Instant,
    pub cancellation: CancellationToken,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompactStrategy {
    Auto,
    Partial,
    Reactive,
}
