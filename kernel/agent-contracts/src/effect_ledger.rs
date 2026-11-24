//! 受信任的副作用账本契约，应用依据已提交的意图决定是否派发。

use crate::{ApprovalBindingRecord, DurableTurnTransition};
use std::{error::Error, fmt};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExternalInvocationKind {
    Provider,
    Tool,
    Executor,
}

impl ExternalInvocationKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Provider => "Provider",
            Self::Tool => "Tool",
            Self::Executor => "Executor",
        }
    }
}

#[derive(Clone, Copy)]
pub struct ExternalInvocationIntent<'a> {
    pub invocation_id: &'a str,
    pub turn_id: &'a str,
    pub session_id: &'a str,
    pub turn_state_version: i64,
    pub kind: ExternalInvocationKind,
    pub plugin_id: &'a str,
    pub plugin_version: &'a str,
    pub idempotency_key: &'a str,
    pub request_digest: &'a str,
    /// 应用扣减本次调用预算后提交的快照。
    pub budget_snapshot_json: &'a str,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[must_use]
pub enum InvocationAdmission {
    Committed,
    Existing,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ExternalInvocationTarget<'a> {
    pub package_digest: &'a str,
    pub capability: &'a str,
    pub action: &'a str,
}

pub struct ReconciliationCandidate {
    pub invocation_id: String,
    pub turn_id: String,
    pub session_id: String,
    pub state_version: i64,
    pub request_digest: String,
    pub idempotency_key: String,
    pub kind: ExternalInvocationKind,
    pub plugin_id: String,
    pub plugin_version: String,
}

/// 编译后的可信驱动只凭原意图读取已确认结果，未知结果不能重派。
pub enum EffectReplay {
    Confirmed(String),
    NotPublished,
    Unconfirmed,
}

pub struct ReconciliationPackage {
    pub plugin_id: String,
    pub version: String,
    pub digest: String,
}

#[derive(Clone, Copy)]
pub enum ReconciliationRoute<'a> {
    Current(Option<ExternalInvocationTarget<'a>>),
    Historical(ExternalInvocationTarget<'a>),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EffectLedgerError {
    Conflict,
    Unavailable,
}

impl fmt::Display for EffectLedgerError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Conflict => "effect intent, approval, or Turn version conflicts",
            Self::Unavailable => "effect ledger is unavailable",
        })
    }
}

impl Error for EffectLedgerError {}

pub trait EffectLedger: Send + Sync {
    fn ensure_available(&self) -> Result<(), EffectLedgerError>;

    /// 核对已消费审批、预算、活跃版本和包 pin，原子提交意图。
    /// 只有首次提交的 Committed 允许发布。
    fn admit(
        &self,
        intent: ExternalInvocationIntent<'_>,
        target: Option<ExternalInvocationTarget<'_>>,
        approval: &ApprovalBindingRecord<'_>,
        now: u64,
    ) -> Result<InvocationAdmission, EffectLedgerError>;

    fn replay(
        &self,
        intent: ExternalInvocationIntent<'_>,
        target: Option<ExternalInvocationTarget<'_>>,
    ) -> Result<EffectReplay, EffectLedgerError>;

    /// 仅驱动明确证明尚未发布时可以关闭意图，查询不到产物不得调用。
    fn mark_unpublished(
        &self,
        intent: ExternalInvocationIntent<'_>,
        target: Option<ExternalInvocationTarget<'_>>,
    ) -> Result<(), EffectLedgerError>;

    fn confirm(
        &self,
        intent: ExternalInvocationIntent<'_>,
        target: Option<ExternalInvocationTarget<'_>>,
        reference: &str,
    ) -> Result<(), EffectLedgerError>;

    fn reconcile_candidates(
        &self,
        kind: ExternalInvocationKind,
        plugin_id: &str,
        version: &str,
        target: Option<ExternalInvocationTarget<'_>>,
    ) -> Result<Vec<ReconciliationCandidate>, EffectLedgerError>;

    fn reconcile_packages(
        &self,
        kind: ExternalInvocationKind,
        capability: &str,
        action: &str,
    ) -> Result<Vec<ReconciliationPackage>, EffectLedgerError>;

    /// 依据正向证据结算原调用，并原子释放当前 Turn 执行槽。
    fn reconcile(
        &self,
        transition: DurableTurnTransition<'_>,
        promotion: Option<DurableTurnTransition<'_>>,
        candidate: &ReconciliationCandidate,
        route: ReconciliationRoute<'_>,
        reference: &str,
    ) -> Result<(), EffectLedgerError>;
}
