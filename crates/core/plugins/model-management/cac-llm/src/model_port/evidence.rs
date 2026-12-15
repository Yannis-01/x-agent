//! 模型端口适配的出站与曝光证据（候选本地类型）。
//!
//! 锁定契约（CodeAgentContracts 72ba818）尚未定义 ExposureEvidence /
//! BeforeSendReceipt / ModelDispatchEvidence；本模块按
//! adapters_and_migration.md 5.1 的最小必需内容在适配层落地，
//! 待契约冻结后对齐。证据只含标识、摘要、计数与时间，不含凭据、
//! 正文、URI 或本机路径。

use agent_runtime_contracts::agent_kernel::ModelDispatchKind;
use core_contracts::TurnId;
use core_contracts::agent_kernel::{AttemptId, Digest, RunId};
use serde::{Deserialize, Serialize};

/// 曝光类别。断线、预览丢弃或崩溃不能证明“未曝光”；证据不可读时
/// 按 Unknown 处理并禁止自动完整重发。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExposureCategory {
    /// 尚未观察到非空正文进入公开投影。
    NotExposed,
    /// 非空正文增量或完成块已经交付公开投影。
    BodyExposed,
    /// 证据不可读；不得据此推断未曝光。
    Unknown,
}

/// 一次逻辑分发内的即时曝光证据。流内可见状态只是局部证据，
/// 不是崩溃后的未曝光证明。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ExposureEvidence {
    /// 因果 Run。
    pub run_id: RunId,
    /// 逻辑模型请求标识。
    pub model_request_id: String,
    /// 最近一次物理发送的 attempt 标识。
    pub attempt_id: AttemptId,
    /// 曝光类别。
    pub category: ExposureCategory,
    /// 已交付的非空可见增量计数。
    pub visible_chunks: u64,
    /// 是否已收到可信用量（非零输入或输出）。
    pub trusted_usage: bool,
    /// 已受理的物理发送次数。
    pub send_count: u64,
}

/// 每次真实出站一份的发送证据（adapters_and_migration.md 5.1）。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ModelDispatchEvidence {
    /// 逻辑 Turn。
    pub turn_id: TurnId,
    /// 因果 Run。
    pub run_id: RunId,
    /// 逻辑模型请求标识。
    pub model_request_id: String,
    /// 本次物理发送的 attempt 标识。
    pub attempt_id: AttemptId,
    /// 最终编码字节摘要。
    pub request_digest: Digest,
    /// 模型绑定摘要。
    pub binding_digest: Digest,
    /// 物理分发形态。
    pub dispatch_kind: ModelDispatchKind,
    /// 是否流式传输。
    pub streaming: bool,
}

/// before_send 同步受理回执（候选本地类型，待契约冻结）。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct BeforeSendReceipt {
    /// 本次物理发送的 attempt 标识。
    pub attempt_id: AttemptId,
    /// 逻辑模型请求标识。
    pub model_request_id: String,
    /// 受理的最终编码字节摘要。
    pub request_digest: Digest,
    /// 模型绑定摘要。
    pub binding_digest: Digest,
    /// 物理分发形态。
    pub dispatch_kind: ModelDispatchKind,
    /// 受理时间（UNIX 毫秒；候选约定，待冻结）。
    pub occurred_at_ms: u64,
    /// 发送证据。
    pub dispatch: ModelDispatchEvidence,
}
