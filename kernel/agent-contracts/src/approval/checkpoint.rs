//! 审批检查点事务的请求、凭据与作用域。

use std::collections::BTreeSet;

#[derive(Clone, Copy)]
pub struct ApprovalBindingRecord<'a> {
    pub approval_id: &'a str,
    pub subject_id: &'a str,
    pub session_id: &'a str,
    pub turn_id: &'a str,
    pub binding_digest: &'a str,
}

pub struct NewApprovalRequest<'a> {
    pub binding: ApprovalBindingRecord<'a>,
    pub plugin_id: &'a str,
    pub parameter_digest: &'a str,
    pub risk: &'a str,
    pub policy_version: &'a str,
    pub expires_at: u64,
    /// 仅运行时生成的安全动作摘要会进入会话公共事件。
    pub overview: Option<ApprovalOverview<'a>>,
}

pub struct ApprovalOverview<'a> {
    pub plugin_version: &'a str,
    pub capability: &'a str,
    pub action: &'a str,
    pub permissions: &'a BTreeSet<String>,
}

/// 等待审批状态引用的检查点及其持久作用域，正文不打印。
#[derive(Eq, PartialEq)]
pub struct StoredApprovalCheckpoint {
    pub checkpoint_id: String,
    pub turn_id: String,
    pub session_id: String,
    pub workspace_id: String,
    pub owner_id: String,
    pub waiting_version: i64,
    pub sealed_json: String,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum LinkedApprovalState {
    Approved,
    Denied,
    Cancelled,
    Expired,
}

pub struct ApprovalRenewalCommand<'a> {
    pub previous_approval_id: &'a str,
    pub request_id: &'a str,
    pub idempotency_key: &'a str,
    pub suspended_version: i64,
}

#[derive(serde::Serialize)]
pub struct ApprovalRenewalReceipt {
    pub approval_id: String,
    pub turn_id: String,
    pub turn_state_version: i64,
}

pub struct ReadyApproval {
    pub turn_id: String,
    pub waiting_version: i64,
    pub state: LinkedApprovalState,
}

#[derive(serde::Serialize)]
pub struct ApprovalRenewalCandidate {
    pub approval_id: String,
    pub session_id: String,
    pub turn_id: String,
    pub turn_state_version: i64,
}

#[derive(serde::Serialize)]
pub struct ApprovalRenewalPage {
    pub candidates: Vec<ApprovalRenewalCandidate>,
    pub next_after: Option<String>,
}

/// 候选窗口中仅向可信宿主逐条提供密封检查点，用于签名和期限校验。
pub type VerifyRenewalCandidate<'a> = dyn FnMut(&str, &StoredApprovalCheckpoint) -> bool + 'a;
