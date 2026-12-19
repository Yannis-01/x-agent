//! compact 的数据结构与错误类型。

use crate::CancellationToken;
use crate::session_management::session::{CommitTicket, Message, MessageId, MessageRevision};
use crate::session_management::transcript::OperationId;
use core_contracts::ModelRef;
use serde::{Deserialize, Serialize};
use std::time::Instant;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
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

/// 摘要引擎的产出：摘要正文与本次生成累计的模型输出 token。
///
/// `output_tokens` 为 0 表示模型未上报用量，由调用方按正文回退本地估算。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CompactSummary {
    pub text: String,
    pub output_tokens: u64,
}

impl From<String> for CompactSummary {
    fn from(text: String) -> Self {
        Self {
            text,
            output_tokens: 0,
        }
    }
}

/// 压缩结果的来源。
///
/// 为何需要：预备摘要由预备插件在 `pre/compact` 事件链中途给出决策来交付，给出决策即结束
/// 事件链，排在它后面的订阅方（会中止、改写自定义指令或自己给出结果的）不会运行。主流程
/// 只有知道结果来自哪一侧，才能判断下游订阅方是否还有机会撤销这次压缩。
///
/// 迁移说明：本枚举随 [`CompactionResult`] 一起迁回 CodeAgentContracts，不得只搬字段不搬语义。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CompactResultOrigin {
    /// 由压缩引擎或下游订阅方生成的普通压缩结果。
    #[default]
    Engine,
    /// 预备摘要：轮次开始时后台预生成、经校验链在 `pre/compact` 上交付。
    Prepared,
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
    /// 生成这条摘要时摘要模型消耗的输出 token（pass 1 + pass 2）；0 表示未知，记账时回退本地估算。
    pub summary_output_tokens: u64,
    pub trigger: CompactTrigger,
    pub messages_summarized: u32,
    pub direction: Option<CompactDirection>,
    pub raw_summary: String,
    /// 提交票据：生成摘要时的操作标识与目标会话修订号。
    ///
    /// 为何需要：摘要生成与提交之间隔着模型调用，期间会话可能继续写入。带票据的结果在提交
    /// 前核对目标修订号，不一致时以可诊断错误结束，而不是把「依据旧内容生成的摘要」写到已经
    /// 变化的历史上。只有能读到生成时会话修订的生成方（手动接管、将来的预备摘要租约）填写；
    /// 压缩引擎路径没有生成时快照，留空即不核对。
    ///
    /// 迁移说明：本字段与 `PreparedLease.ticket` 迁回 CodeAgentContracts 时必须一起搬，
    /// 两处票据各说各话会导致租约交付与提交校验对不上。
    pub commit_ticket: Option<CommitTicket>,
    /// 结果来源；主流程据此判断下游订阅方是否还有机会撤销这次压缩。
    ///
    /// 迁移说明：随本结构与 [`CompactResultOrigin`] 一起迁回 CodeAgentContracts。
    pub origin: CompactResultOrigin,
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
    /// 压缩后是否允许自动继续，来自 `post/compact` 决策。
    pub autocontinue: bool,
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
        /// 稳定分类标识（`compact_error_kind` 的取值）。
        ///
        /// 传输层按它映射状态码、自动压缩按它决定是否计入熔断，不再从 `error` 的
        /// `Debug` 全文里做子串匹配（文案一改就静默退化）。`error` 仍然保留可诊断细节。
        kind: &'static str,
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
    /// 提交票据的目标修订号与当前会话修订不一致。
    ///
    /// 为何需要：摘要生成之后会话已有新消息写入时，这份摘要依据的内容已不是提交要替换的
    /// 内容。用独立变体与 `RevisionConflict` 区分：后者是写入仲裁的瞬时冲突、可以重试，前者
    /// 只能由调用方重新生成摘要，不得静默改用最新修订提交。
    CommitTicketMismatch,
    ValidationFailed(String),
    /// 目标会话不存在（从未创建、已被删除，或会话 ID 非法）。
    ///
    /// 为何需要独立变体：压缩入口在确认会话存在之前不发布任何 `compaction/*` 事件，调用方
    /// 需要把「会话不存在」当 404 而不是通用的引擎失败。此前靠 `Engine("SessionNotFound")`
    /// 的正文匹配传递，文案一改就静默退化为内部错误。
    SessionNotFound,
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
