//! 运行时审批的绑定、脱敏待办及原子决定提交。

use crate::DurableTurnTransition;
use serde::Serialize;
use std::{error::Error, fmt};

mod checkpoint;
mod policy_audit;
pub use checkpoint::*;
pub use policy_audit::*;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RuntimeApprovalBinding {
    pub approval_id: String,
    pub subject_id: String,
    pub session_id: String,
    pub turn_id: String,
    pub binding_digest: String,
}

impl RuntimeApprovalBinding {
    pub fn as_record(&self) -> ApprovalBindingRecord<'_> {
        ApprovalBindingRecord {
            approval_id: &self.approval_id,
            subject_id: &self.subject_id,
            session_id: &self.session_id,
            turn_id: &self.turn_id,
            binding_digest: &self.binding_digest,
        }
    }
}

/// 只提供展示和决定所需的字段，原始工具参数与检查点由服务端持有。
#[derive(Debug, Serialize)]
pub struct PendingRuntimeApproval {
    pub approval_id: String,
    pub session_id: String,
    pub turn_id: String,
    pub turn_state_version: i64,
    pub expires_at: u64,
    pub plugin_id: String,
    pub plugin_version: String,
    pub capability: String,
    pub action: String,
    pub risk: String,
    pub permissions: Vec<String>,
    pub parameter_digest: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RuntimeApprovalDecisionKind {
    Approved,
    Denied,
    Cancelled,
}

impl RuntimeApprovalDecisionKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Approved => "approved",
            Self::Denied => "denied",
            Self::Cancelled => "cancelled",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct RuntimeApprovalDecision<'a> {
    pub binding: &'a RuntimeApprovalBinding,
    pub request_id: &'a str,
    pub idempotency_key: &'a str,
    pub decision_digest: &'a str,
    pub decision: RuntimeApprovalDecisionKind,
    pub turn_state_version: i64,
    pub now: u64,
}

/// 接入层根据可信会话身份构建此值，设备标识不能由审批表单提供。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RuntimeApprovalActor<'a> {
    Trusted,
    OwnerDevice(&'a str),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RuntimeApprovalStoreError {
    NotFound,
    StateConflict,
    IdempotencyConflict,
    SessionRecoveryRequired,
    WriteContention,
    OutcomeUnknown,
    Unavailable,
}

impl fmt::Display for RuntimeApprovalStoreError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::NotFound => "runtime approval or Session is unavailable to this identity",
            Self::StateConflict => "runtime approval binding, version, or decision changed",
            Self::IdempotencyConflict => "runtime approval idempotency command conflicts",
            Self::SessionRecoveryRequired => "Session requires recovery",
            Self::WriteContention => "runtime approval write is temporarily busy",
            Self::OutcomeUnknown => "runtime approval write outcome is unknown",
            Self::Unavailable => "runtime approval persistence is unavailable",
        })
    }
}

impl Error for RuntimeApprovalStoreError {}

/// 供阻塞工作线程调用的可信存储。关联审批与检查点必须共享同一后端代次。
pub trait RuntimeApprovalStore: Send + Sync {
    /// 自动决定的审计按原请求绑定去重。回执不能代替每次授权评估。
    fn audit_policy_evaluation(
        &self,
        audit: PolicyEvaluationAudit<'_>,
    ) -> Result<(), RuntimeApprovalStoreError>;

    /// 原子提交传统启动器的待审批记录及该 Turn 对应的会话事实。
    fn create_legacy_approval(
        &self,
        approval: NewApprovalRequest<'_>,
    ) -> Result<(), RuntimeApprovalStoreError>;

    /// 核对传统审批的持久绑定、有效期和活动版本。授权还须存在已提交批准回执。
    fn verify_legacy_approval(
        &self,
        binding: &ApprovalBindingRecord<'_>,
        now: u64,
        affirming: bool,
    ) -> Result<(), RuntimeApprovalStoreError>;

    fn pending(
        &self,
        session_id: &str,
        subject_id: &str,
    ) -> Result<Option<PendingRuntimeApproval>, RuntimeApprovalStoreError>;

    fn binding(
        &self,
        approval_id: &str,
    ) -> Result<Option<RuntimeApprovalBinding>, RuntimeApprovalStoreError>;

    /// 仅核对原绑定、版本和命令回执。回放不授予新的执行权限。
    fn replay_decision(
        &self,
        command: RuntimeApprovalDecision<'_>,
    ) -> Result<bool, RuntimeApprovalStoreError>;

    /// 复核绑定、当前版本、有效期及调用设备，原子提交决定、回执、审计与会话事实。
    fn commit_decision(
        &self,
        command: RuntimeApprovalDecision<'_>,
        actor: RuntimeApprovalActor<'_>,
    ) -> Result<(), RuntimeApprovalStoreError>;

    fn checkpoint(
        &self,
        turn_id: &str,
        waiting_version: i64,
    ) -> Result<Option<StoredApprovalCheckpoint>, RuntimeApprovalStoreError>;

    /// 原子提交等待状态、密封检查点和可选的运行时审批请求。
    fn commit_waiting(
        &self,
        change: DurableTurnTransition<'_>,
        model_step: u32,
        sealed_json: &str,
        approval: Option<NewApprovalRequest<'_>>,
    ) -> Result<(), RuntimeApprovalStoreError>;

    /// 在同一事务中复核原始检查点和可选的审批决定，并消费等待版本。
    fn consume_checkpoint(
        &self,
        change: DurableTurnTransition<'_>,
        checkpoint: &StoredApprovalCheckpoint,
        approval: Option<(ApprovalBindingRecord<'_>, u64)>,
    ) -> Result<(), RuntimeApprovalStoreError>;

    /// 原子消费拒绝、取消或过期决定，必要时同时提升下一次执行。
    fn close_checkpoint(
        &self,
        change: DurableTurnTransition<'_>,
        checkpoint: &StoredApprovalCheckpoint,
        binding: ApprovalBindingRecord<'_>,
        disposition: LinkedApprovalState,
        promotion: Option<DurableTurnTransition<'_>>,
    ) -> Result<(), RuntimeApprovalStoreError>;

    fn replay_renewal(
        &self,
        command: &ApprovalRenewalCommand<'_>,
    ) -> Result<Option<ApprovalRenewalReceipt>, RuntimeApprovalStoreError>;

    fn renewable_checkpoint(
        &self,
        command: &ApprovalRenewalCommand<'_>,
    ) -> Result<Option<StoredApprovalCheckpoint>, RuntimeApprovalStoreError>;

    /// 原子替换过期检查点，提交新的等待状态、待审批记录与续期回执。
    fn renew_checkpoint(
        &self,
        command: &ApprovalRenewalCommand<'_>,
        change: DurableTurnTransition<'_>,
        previous: &StoredApprovalCheckpoint,
        sealed_json: &str,
        approval: NewApprovalRequest<'_>,
    ) -> Result<(), RuntimeApprovalStoreError>;

    /// 事务提交后触发快照策略。该观察操作不改变事务结果。
    fn after_checkpoint_transition(
        &self,
        session_id: &str,
        snapshot_id: &str,
        schema: &str,
    ) -> Result<(), RuntimeApprovalStoreError>;

    fn read_ready(&self) -> Result<Vec<ReadyApproval>, RuntimeApprovalStoreError>;

    /// 验证原始检查点与等待版本仍相同，原子提交期限暂停事实。
    fn suspend_checkpoint(
        &self,
        change: DurableTurnTransition<'_>,
        checkpoint: &StoredApprovalCheckpoint,
    ) -> Result<(), RuntimeApprovalStoreError>;

    fn renewal_candidates(
        &self,
        after: Option<&str>,
        verify: &mut VerifyRenewalCandidate<'_>,
    ) -> Result<ApprovalRenewalPage, RuntimeApprovalStoreError>;
}
