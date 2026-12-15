//! 只读遗留事实读取器（PR-8，adapters_and_migration.md 4.2/5.1/8.2 第 2 步）。
//!
//! 只读读取 v1／v2 遗留状态（转录消息、持久 Turn 与签名检查点、EffectLedger
//! 副作用记录、审批记录），规范化为遗留事实包：剥离易失字段（写入时刻、用量、
//! 预算快照、原始正文与工具参数），保留语义序列、副作用计数证据、终态与审批
//! 状态。本模块不写内核 RunStore，不写任何遗留存储，不驱动执行。
//!
//! 来源接缝（trait）均为只读查询：
//! - 转录：生产路径经 [read_transcript_entries] 调用 TranscriptApi.read_events；
//! - 副作用：[EffectLedgerFactSource] 直接复用真实 EffectLedger 的
//!   reconcile_candidates 只读扫描；replay 需要原意图（含预算快照）才能分类
//!   Confirmed/NotPublished，读取器不持有原意图时保守按 Unconfirmed 导入，
//!   绝不推断为已取消（adapters_and_migration.md 5.3）。
//! - Turn/检查点/审批：生产导出须先停顿旧写者（8.2 第 1 步盘点冻结），
//!   本 PR 只提供接缝与规范化，存活快照导出留待切流裁决。
//!
//! 内核侧只读投影经 [read_kernel_facts] 分页读取 RunStore.history，构造
//! [KernelFactSnapshot] 供冲突检测消费；不提交任何事实。

use std::collections::BTreeMap;
use std::sync::Arc;

use agent_runtime_contracts::agent_kernel::{AgentKernelRunStoreService, HistoryQuery};
use agent_runtime_contracts::{
    EffectLedger, EffectReplay, ExternalInvocationKind, ExternalInvocationTarget,
};
use authorization_and_approval_contracts::StoredApprovalCheckpoint;
use codeagent_plugin_agent_kernel::digest;
use context_management_contracts::transcript::{
    EntryRecord, ReadParams, ReadRange, TranscriptApi, TranscriptTarget,
};
use core_contracts::agent_kernel::{CommitSeq, FactEnvelope};
use core_contracts::{SessionId, TurnId, TurnState};
use serde::Serialize;

use super::MigrationError;

/// 只读导入批次上限缺省值（adapters_and_migration.md 9 migration.batch_limit，
/// 候选值待契约冻结）。
pub const DEFAULT_BATCH_LIMIT: u32 = 1_000;

/// 内核事实分页读取的最大页数护栏：防止异常存储导致无界扫描。
const MAX_KERNEL_FACT_PAGES: u32 = 1_024;

/// 转录来源接缝：按修订增量只读读取会话转录条目。
pub trait LegacyTranscriptSource: Send + Sync {
    /// 读取修订严格大于 after_revision 的条目，至多 limit 条，按修订升序。
    fn read_entries(
        &self,
        session_id: &str,
        after_revision: Option<u64>,
        limit: u32,
    ) -> Result<Vec<EntryRecord>, MigrationError>;
}

/// 持久 Turn 与签名检查点来源接缝（只读）。
pub trait LegacyTurnSource: Send + Sync {
    /// 读取会话的持久 Turn 状态记录。
    fn read_turns(&self, session_id: &str) -> Result<Vec<LegacyTurnRecord>, MigrationError>;
    /// 读取会话的等待审批检查点（含封存 JSON）。
    fn read_checkpoints(
        &self,
        session_id: &str,
    ) -> Result<Vec<StoredApprovalCheckpoint>, MigrationError>;
}

/// 副作用记录来源接缝（只读）。
pub trait LegacyEffectSource: Send + Sync {
    /// 读取会话的副作用调用记录。
    fn read_effects(&self, session_id: &str) -> Result<Vec<LegacyEffectRecord>, MigrationError>;
}

/// 审批记录来源接缝（只读）。
pub trait LegacyApprovalSource: Send + Sync {
    /// 读取会话的审批记录（含在途 Pending）。
    fn read_approvals(&self, session_id: &str)
    -> Result<Vec<LegacyApprovalRecord>, MigrationError>;
}

/// 一条持久 Turn 的只读记录。state_version 只作追溯，不充当新序号。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LegacyTurnRecord {
    /// 旧 Turn 标识（v1 持久 Turn 或 v2 内部 Turn）。
    pub legacy_turn_id: String,
    /// 观测到的 v2 Runtime Run 标识（如有）。
    pub legacy_run_id: Option<String>,
    /// 客户端显式 prompt 身份（如有）；缺省时由协调器派生并标注粒度待裁决。
    pub prompt_key: Option<String>,
    /// 旧 Turn 状态。
    pub state: TurnState,
    /// 旧状态版本（追溯数据）。
    pub state_version: i64,
}

/// 副作用调用的证据状态：Confirmed 须有真实回执引用；Unconfirmed 不等于未执行。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LegacyEffectState {
    /// 已确认执行，持有结果引用摘要。
    Confirmed,
    /// 有明确未发布证据（可信 NotExecuted 的前置证据）。
    NotPublished,
    /// 已接纳但结果未知：保守导入，禁止推断为已取消。
    Unconfirmed,
}

/// 一条副作用调用的只读记录（EffectLedger 语义）。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LegacyEffectRecord {
    /// 调用标识。
    pub invocation_id: String,
    /// 归属旧 Turn。
    pub legacy_turn_id: String,
    /// 幂等键（v1 为 approval_id）。
    pub idempotency_key: String,
    /// 请求摘要（64 位十六进制）。
    pub request_digest: String,
    /// 旧状态版本（追溯数据）。
    pub state_version: i64,
    /// 调用类别。
    pub kind: ExternalInvocationKind,
    /// 插件标识。
    pub plugin_id: String,
    /// 插件版本。
    pub plugin_version: String,
    /// 证据状态。
    pub state: LegacyEffectState,
    /// 已确认结果引用的摘要；不携带引用原文（可能含本机路径）。
    pub reference_digest: Option<String>,
}

/// 审批状态（v2 在途审批与终态的规范化类别）。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LegacyApprovalState {
    /// 在途等待答复：不伪造终态，须人工/resolve 续接。
    Pending,
    /// 已批准。
    Approved,
    /// 已拒绝。
    Denied,
    /// 已取消。
    Cancelled,
    /// 已过期。
    Expired,
}

/// 一条审批的只读记录。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LegacyApprovalRecord {
    /// 审批标识（保留同一公开 approval_id）。
    pub approval_id: String,
    /// 归属旧 Turn。
    pub legacy_turn_id: String,
    /// 审批状态。
    pub state: LegacyApprovalState,
    /// 最终参数摘要。
    pub parameter_digest: String,
    /// 审批绑定摘要（如有）。
    pub binding_digest: Option<String>,
}

/// 遗留事实包：规范化后的只读导入内容，不含易失字段与原始正文。
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LegacyFactBundle {
    /// 来源会话。
    pub session_id: String,
    /// 转录语义序列（按修订升序）。
    pub messages: Vec<LegacyMessageFact>,
    /// 持久 Turn 终态记录。
    pub turns: Vec<LegacyTurnFact>,
    /// 签名检查点记录。
    pub checkpoints: Vec<LegacyCheckpointFact>,
    /// 副作用记录。
    pub effects: Vec<LegacyEffectFact>,
    /// 审批记录。
    pub approvals: Vec<LegacyApprovalFact>,
    /// 本次读到的最大转录修订（水印续读位置）。
    pub transcript_head: Option<u64>,
}

/// 转录消息的语义类别。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LegacyMessageRole {
    /// 用户输入。
    User,
    /// 模型回复。
    Assistant,
    /// 工具结果。
    Tool,
    /// 系统记录。
    System,
    /// 附件。
    Attachment,
    /// 扩展。
    Extension,
    /// 元数据条目（isMeta）。
    Meta,
    /// 其他非消息条目（标题/摘要/边界等）。
    Other,
}

/// 规范化转录消息：保留语义序列与身份，正文只留摘要。
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct LegacyMessageFact {
    /// 转录修订（语义顺序）。
    pub revision: u64,
    /// 语义类别。
    pub role: LegacyMessageRole,
    /// 公开消息标识（如有）。
    pub message_id: Option<String>,
    /// 客户端 prompt 标识（如有）。
    pub prompt_id: Option<String>,
    /// 首个工具调用/结果关联标识（如有）。
    pub tool_call_id: Option<String>,
    /// 内容规范 JSON 的 SHA-256 摘要；不携带正文。
    pub content_digest: String,
    /// 是否装配补全条目（补出的 unknown 文本不冒充原持久回执）。
    pub synthesized: bool,
}

/// 规范化持久 Turn 记录。
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct LegacyTurnFact {
    /// 旧 Turn 标识。
    pub legacy_turn_id: String,
    /// 观测到的 v2 Run 标识。
    pub legacy_run_id: Option<String>,
    /// 客户端显式 prompt 身份。
    pub prompt_key: Option<String>,
    /// 旧 Turn 状态（序列化为稳定持久化名）。
    #[serde(serialize_with = "serialize_turn_state")]
    pub state: TurnState,
    /// 旧状态版本（追溯数据）。
    pub state_version: i64,
}

/// TurnState 以稳定持久化名进入报告，不依赖外部 serde 实现。
fn serialize_turn_state<S>(state: &TurnState, serializer: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    serializer.serialize_str(state.as_persisted_name())
}

/// 规范化签名检查点：封存内容只提取语义字段，seal 以摘要定位。
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct LegacyCheckpointFact {
    /// 检查点标识。
    pub checkpoint_id: String,
    /// 归属旧 Turn。
    pub legacy_turn_id: String,
    /// 来源会话。
    pub session_id: String,
    /// 工作区标识。
    pub workspace_id: String,
    /// 归属主体（封存 subject_id，缺省回退外层 owner_id）。
    pub subject_id: String,
    /// 外层等待版本。
    pub waiting_version: i64,
    /// 封存 JSON 的 SHA-256 摘要（水印位置证据）。
    pub seal_digest: String,
    /// 封存内的审批标识（可读时）。
    pub approval_id: Option<String>,
    /// 封存内待执行调用标识（可读时）。
    pub pending_call_id: Option<String>,
    /// 待执行调用参数摘要（可读时；不携带参数原文）。
    pub pending_args_digest: Option<String>,
    /// 封存内等待版本（可读时）；与外层不一致即绑定冲突。
    pub seal_pause_version: Option<i64>,
    /// 封存内容是否可读。
    pub readable: bool,
}

/// 规范化副作用记录。
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct LegacyEffectFact {
    /// 调用标识。
    pub invocation_id: String,
    /// 归属旧 Turn。
    pub legacy_turn_id: String,
    /// 幂等键。
    pub idempotency_key: String,
    /// 请求摘要。
    pub request_digest: String,
    /// 旧状态版本（追溯数据）。
    pub state_version: i64,
    /// 调用类别名。
    pub kind: String,
    /// 插件标识。
    pub plugin_id: String,
    /// 插件版本。
    pub plugin_version: String,
    /// 证据状态。
    pub state: LegacyEffectState,
    /// 已确认结果引用摘要。
    pub reference_digest: Option<String>,
}

/// 规范化审批记录。
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct LegacyApprovalFact {
    /// 审批标识。
    pub approval_id: String,
    /// 归属旧 Turn。
    pub legacy_turn_id: String,
    /// 审批状态。
    pub state: LegacyApprovalState,
    /// 最终参数摘要。
    pub parameter_digest: String,
    /// 审批绑定摘要。
    pub binding_digest: Option<String>,
}

/// 四类只读来源的装配集合。
pub struct LegacySources {
    /// 转录来源。
    pub transcript: Arc<dyn LegacyTranscriptSource>,
    /// Turn 与检查点来源。
    pub turns: Arc<dyn LegacyTurnSource>,
    /// 副作用来源。
    pub effects: Arc<dyn LegacyEffectSource>,
    /// 审批来源。
    pub approvals: Arc<dyn LegacyApprovalSource>,
}

/// 只读遗留事实读取器：规范化四类来源为遗留事实包，不写任何存储。
pub struct LegacyFactReader {
    sources: LegacySources,
    batch_limit: u32,
}

impl LegacyFactReader {
    /// 以缺省批次上限构造。
    pub fn new(sources: LegacySources) -> Self {
        Self {
            sources,
            batch_limit: DEFAULT_BATCH_LIMIT,
        }
    }

    /// 以有界批次上限构造；0 按输入错误拒绝。
    pub fn with_batch_limit(
        sources: LegacySources,
        batch_limit: u32,
    ) -> Result<Self, MigrationError> {
        if batch_limit == 0 {
            return Err(MigrationError::InvalidEvidence(
                "migration batch limit must be positive".to_owned(),
            ));
        }
        Ok(Self {
            sources,
            batch_limit,
        })
    }

    /// 只读读取并规范化一个会话的遗留事实包。
    ///
    /// transcript_after 为水印续读位置：只读修订严格大于它的转录条目；
    /// 其余来源按对象身份全量读取，由协调器按水印幂等去重。
    pub fn read_bundle(
        &self,
        session_id: &str,
        transcript_after: Option<u64>,
    ) -> Result<LegacyFactBundle, MigrationError> {
        if session_id.is_empty() || session_id.trim() != session_id {
            return Err(MigrationError::InvalidEvidence(
                "legacy session id must be nonempty without leading or trailing whitespace"
                    .to_owned(),
            ));
        }
        let entries =
            self.sources
                .transcript
                .read_entries(session_id, transcript_after, self.batch_limit)?;
        let mut messages = Vec::new();
        let mut transcript_head: Option<u64> = None;
        for entry in &entries {
            messages.push(normalize_message(entry)?);
            transcript_head = Some(match transcript_head {
                Some(head) => head.max(entry.revision),
                None => entry.revision,
            });
        }
        let turn_records = self.sources.turns.read_turns(session_id)?;
        let mut turns = Vec::new();
        for record in &turn_records {
            turns.push(normalize_turn(record)?);
        }
        let checkpoint_records = self.sources.turns.read_checkpoints(session_id)?;
        let checkpoints = checkpoint_records
            .iter()
            .map(normalize_checkpoint)
            .collect::<Vec<_>>();
        let effect_records = self.sources.effects.read_effects(session_id)?;
        let mut effects = Vec::new();
        for record in &effect_records {
            effects.push(normalize_effect(record)?);
        }
        let approval_records = self.sources.approvals.read_approvals(session_id)?;
        let mut approvals = Vec::new();
        for record in &approval_records {
            approvals.push(normalize_approval(record)?);
        }
        Ok(LegacyFactBundle {
            session_id: session_id.to_owned(),
            messages,
            turns,
            checkpoints,
            effects,
            approvals,
            transcript_head,
        })
    }
}

/// 校验旧身份字段非空且无首尾空白。
fn validate_legacy_id(value: &str, label: &str) -> Result<(), MigrationError> {
    if value.is_empty() || value.trim() != value {
        return Err(MigrationError::InvalidEvidence(format!(
            "{label} must be nonempty without leading or trailing whitespace"
        )));
    }
    Ok(())
}

/// 规范化一条转录条目：剥离写入时刻/链 UUID/用量/正文，保留语义序列与身份。
pub fn normalize_message(record: &EntryRecord) -> Result<LegacyMessageFact, MigrationError> {
    let entry = &record.entry;
    let type_text = entry.get("type").and_then(|value| value.as_str());
    let is_meta = entry
        .get("isMeta")
        .and_then(|value| value.as_bool())
        .unwrap_or(false);
    let role = if is_meta {
        LegacyMessageRole::Meta
    } else {
        match type_text {
            Some("user") => LegacyMessageRole::User,
            Some("assistant") => LegacyMessageRole::Assistant,
            Some("tool") => LegacyMessageRole::Tool,
            Some("system") => LegacyMessageRole::System,
            Some("attachment") => LegacyMessageRole::Attachment,
            Some("extension") => LegacyMessageRole::Extension,
            _ => LegacyMessageRole::Other,
        }
    };
    let message = entry.get("message");
    let message_id = message
        .and_then(|value| value.get("id"))
        .and_then(|value| value.as_str())
        .map(str::to_owned);
    let prompt_id = entry
        .get("promptId")
        .and_then(|value| value.as_str())
        .map(str::to_owned);
    let synthesized = message
        .and_then(|value| value.get("synthesized"))
        .and_then(|value| value.as_bool())
        .unwrap_or(false);
    let content = message
        .and_then(|value| value.get("content"))
        .unwrap_or(entry);
    let tool_call_id = content
        .as_array()
        .and_then(|blocks| {
            blocks.iter().find_map(|block| {
                let part_type = block.get("part_type").and_then(|value| value.as_str());
                match part_type {
                    Some("tool_use") => block.get("id").and_then(|value| value.as_str()),
                    Some("tool_result") => {
                        block.get("tool_use_id").and_then(|value| value.as_str())
                    }
                    _ => None,
                }
            })
        })
        .map(str::to_owned);
    let canonical = digest::canonical_json(content)?;
    Ok(LegacyMessageFact {
        revision: record.revision,
        role,
        message_id,
        prompt_id,
        tool_call_id,
        content_digest: digest::sha256_hex(canonical.as_bytes()),
        synthesized,
    })
}

/// 规范化持久 Turn 记录。
pub fn normalize_turn(record: &LegacyTurnRecord) -> Result<LegacyTurnFact, MigrationError> {
    validate_legacy_id(&record.legacy_turn_id, "legacy turn id")?;
    Ok(LegacyTurnFact {
        legacy_turn_id: record.legacy_turn_id.clone(),
        legacy_run_id: record.legacy_run_id.clone(),
        prompt_key: record.prompt_key.clone(),
        state: record.state,
        state_version: record.state_version,
    })
}

/// 规范化签名检查点：外层字段可信；封存 JSON 不可读时标记 readable=false，
/// 由协调器登记证据不可读冲突，不伪造审批身份。
pub fn normalize_checkpoint(record: &StoredApprovalCheckpoint) -> LegacyCheckpointFact {
    let seal_digest = digest::sha256_hex(record.sealed_json.as_bytes());
    let parsed: Option<serde_json::Value> = serde_json::from_str(&record.sealed_json).ok();
    let seal_text = |key: &str| -> Option<String> {
        parsed
            .as_ref()
            .and_then(|value| value.get(key))
            .and_then(|value| value.as_str())
            .map(str::to_owned)
    };
    let approval_id = seal_text("approval_id");
    let pending_call_id = parsed
        .as_ref()
        .and_then(|value| value.get("call"))
        .and_then(|value| value.get("call_id"))
        .and_then(|value| value.as_str())
        .map(str::to_owned);
    let pending_args_digest = parsed
        .as_ref()
        .and_then(|value| value.get("call"))
        .and_then(|value| value.get("text"))
        .and_then(|value| value.as_str())
        .map(|text| digest::sha256_hex(text.as_bytes()));
    let seal_pause_version = parsed
        .as_ref()
        .and_then(|value| value.get("pause_version"))
        .and_then(|value| value.as_i64());
    let subject_id = seal_text("subject_id").unwrap_or_else(|| record.owner_id.clone());
    LegacyCheckpointFact {
        checkpoint_id: record.checkpoint_id.clone(),
        legacy_turn_id: record.turn_id.clone(),
        session_id: record.session_id.clone(),
        workspace_id: record.workspace_id.clone(),
        subject_id,
        waiting_version: record.waiting_version,
        seal_digest,
        approval_id,
        pending_call_id,
        pending_args_digest,
        seal_pause_version,
        readable: parsed.is_some(),
    }
}

/// 规范化副作用记录。
pub fn normalize_effect(record: &LegacyEffectRecord) -> Result<LegacyEffectFact, MigrationError> {
    validate_legacy_id(&record.invocation_id, "invocation id")?;
    validate_legacy_id(&record.idempotency_key, "idempotency key")?;
    Ok(LegacyEffectFact {
        invocation_id: record.invocation_id.clone(),
        legacy_turn_id: record.legacy_turn_id.clone(),
        idempotency_key: record.idempotency_key.clone(),
        request_digest: record.request_digest.clone(),
        state_version: record.state_version,
        kind: record.kind.as_str().to_owned(),
        plugin_id: record.plugin_id.clone(),
        plugin_version: record.plugin_version.clone(),
        state: record.state,
        reference_digest: record.reference_digest.clone(),
    })
}

/// 规范化审批记录。
pub fn normalize_approval(
    record: &LegacyApprovalRecord,
) -> Result<LegacyApprovalFact, MigrationError> {
    validate_legacy_id(&record.approval_id, "approval id")?;
    Ok(LegacyApprovalFact {
        approval_id: record.approval_id.clone(),
        legacy_turn_id: record.legacy_turn_id.clone(),
        state: record.state,
        parameter_digest: record.parameter_digest.clone(),
        binding_digest: record.binding_digest.clone(),
    })
}

/// 把账本 replay 证据分类为副作用状态；Confirmed 引用只保留摘要。
///
/// 供持有原意图（含预算快照）的 v1 恢复驱动在导出时调用；读取器自身
/// 不重建意图，也不调用任何写入口。
pub fn classify_replay(replay: EffectReplay) -> (LegacyEffectState, Option<String>) {
    match replay {
        EffectReplay::Confirmed(reference) => (
            LegacyEffectState::Confirmed,
            Some(digest::sha256_hex(reference.as_bytes())),
        ),
        EffectReplay::NotPublished => (LegacyEffectState::NotPublished, None),
        EffectReplay::Unconfirmed => (LegacyEffectState::Unconfirmed, None),
    }
}

/// 副作用目标身份（拥有型，供只读扫描构造借用视图）。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EffectTargetIdentity {
    /// 包摘要。
    pub package_digest: String,
    /// 能力名。
    pub capability: String,
    /// 动作名。
    pub action: String,
}

/// 真实 EffectLedger 的只读事实来源：仅调用 reconcile_candidates 扫描。
///
/// 候选记录一律按 Unconfirmed 导入：replay 分类需要原意图的预算快照，
/// 读取器不持有原意图时不重建、不猜测，保守保留未知证据（5.3）。
pub struct EffectLedgerFactSource {
    ledger: Arc<dyn EffectLedger>,
    kind: ExternalInvocationKind,
    plugin_id: String,
    plugin_version: String,
    target: Option<EffectTargetIdentity>,
}

impl EffectLedgerFactSource {
    /// 以账本句柄与扫描边界构造。
    pub fn new(
        ledger: Arc<dyn EffectLedger>,
        kind: ExternalInvocationKind,
        plugin_id: impl Into<String>,
        plugin_version: impl Into<String>,
    ) -> Self {
        Self {
            ledger,
            kind,
            plugin_id: plugin_id.into(),
            plugin_version: plugin_version.into(),
            target: None,
        }
    }

    /// 限定产物目标边界。
    pub fn with_target(mut self, target: EffectTargetIdentity) -> Self {
        self.target = Some(target);
        self
    }
}

impl LegacyEffectSource for EffectLedgerFactSource {
    fn read_effects(&self, session_id: &str) -> Result<Vec<LegacyEffectRecord>, MigrationError> {
        let target = self
            .target
            .as_ref()
            .map(|identity| ExternalInvocationTarget {
                package_digest: &identity.package_digest,
                capability: &identity.capability,
                action: &identity.action,
            });
        let candidates = self
            .ledger
            .reconcile_candidates(self.kind, &self.plugin_id, &self.plugin_version, target)
            .map_err(|error| {
                MigrationError::SourceUnavailable(format!("effect ledger scan: {error}"))
            })?;
        Ok(candidates
            .into_iter()
            .filter(|candidate| candidate.session_id == session_id)
            .map(|candidate| LegacyEffectRecord {
                invocation_id: candidate.invocation_id,
                legacy_turn_id: candidate.turn_id,
                idempotency_key: candidate.idempotency_key,
                request_digest: candidate.request_digest,
                state_version: candidate.state_version,
                kind: candidate.kind,
                plugin_id: candidate.plugin_id,
                plugin_version: candidate.plugin_version,
                state: LegacyEffectState::Unconfirmed,
                reference_digest: None,
            })
            .collect())
    }
}

/// 只读读取会话转录（生产路径）：经 TranscriptApi.read_events 增量读取。
pub async fn read_transcript_entries(
    api: &dyn TranscriptApi,
    session_id: &SessionId,
    after_revision: Option<u64>,
    limit: u32,
) -> Result<Vec<EntryRecord>, MigrationError> {
    let params = ReadParams {
        range: ReadRange {
            from: after_revision
                .map(|revision| revision.saturating_add(1))
                .unwrap_or(0),
            to: None,
            limit: Some(limit),
        },
        limit: Some(limit),
        ..ReadParams::default()
    };
    api.read_events(&TranscriptTarget::Session(session_id.clone()), &params)
        .await
        .map_err(|error| MigrationError::SourceUnavailable(format!("transcript read: {error:?}")))
}

/// 内核已提交事实的只读快照：按 Turn 写域组织，供冲突检测消费。
#[derive(Default)]
pub struct KernelFactSnapshot {
    turns: BTreeMap<String, Vec<FactEnvelope>>,
}

impl KernelFactSnapshot {
    /// 构造空快照。
    pub fn new() -> Self {
        Self::default()
    }

    /// 登记一个 Turn 的已提交事实（只读投影，不写 RunStore）。
    pub fn insert(&mut self, turn_id: &TurnId, facts: Vec<FactEnvelope>) {
        self.turns.insert(turn_id.as_str().to_owned(), facts);
    }

    /// 读取一个 Turn 的已提交事实；未登记时为空。
    pub fn facts_for(&self, turn_id: &TurnId) -> &[FactEnvelope] {
        self.turns
            .get(turn_id.as_str())
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }
}

/// 只读分页读取一个 Turn 的内核已提交事实（生产路径）：仅调用 RunStore.history。
pub async fn read_kernel_facts(
    store: &AgentKernelRunStoreService,
    turn_id: &TurnId,
) -> Result<Vec<FactEnvelope>, MigrationError> {
    let mut facts = Vec::new();
    let mut after: Option<CommitSeq> = None;
    for _page in 0..MAX_KERNEL_FACT_PAGES {
        let page = store
            .api
            .history(HistoryQuery {
                turn_id: turn_id.clone(),
                run_id: None,
                after_commit_seq: after,
                limit: 500,
            })
            .await?;
        facts.extend(page.facts);
        match page.next {
            Some(next) if after.is_none_or(|previous| next > previous) => after = Some(next),
            _ => return Ok(facts),
        }
    }
    Err(MigrationError::SourceUnavailable(
        "kernel history scan exceeded the page guard".to_owned(),
    ))
}
