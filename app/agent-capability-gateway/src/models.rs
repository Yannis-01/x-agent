//! 能力请求、风险、审批和错误模型。

use std::collections::BTreeSet;
use thiserror::Error;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum RiskLevel {
    Low,
    Medium,
    High,
    Critical,
}

/// 可信规则对既定授权的附加限制。超过阈值的风险仍保留原始审批绑定。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CapabilityRestriction {
    ApprovalAbove(RiskLevel),
    Deny,
}

impl CapabilityRestriction {
    pub(crate) fn stricter(self, other: Self) -> Self {
        match (self, other) {
            (Self::ApprovalAbove(left), Self::ApprovalAbove(right)) => {
                Self::ApprovalAbove(left.min(right))
            }
            _ => Self::Deny,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CapabilityRequest {
    pub request_id: String,
    pub subject_id: String,
    pub session_id: String,
    pub turn_id: String,
    pub plugin_id: String,
    pub plugin_version: String,
    pub capability: String,
    pub action: String,
    pub parameter_digest: String,
    pub permissions: BTreeSet<String>,
    pub risk: RiskLevel,
    pub policy_version: String,
    pub now: u64,
}

impl CapabilityRequest {
    pub(crate) fn validate(&self) -> Result<(), GatewayError> {
        for (name, value) in [
            ("request_id", self.request_id.as_str()),
            ("subject_id", self.subject_id.as_str()),
            ("session_id", self.session_id.as_str()),
            ("turn_id", self.turn_id.as_str()),
            ("plugin_id", self.plugin_id.as_str()),
            ("plugin_version", self.plugin_version.as_str()),
            ("capability", self.capability.as_str()),
            ("action", self.action.as_str()),
            ("parameter_digest", self.parameter_digest.as_str()),
            ("policy_version", self.policy_version.as_str()),
        ] {
            if value.trim().is_empty() {
                return Err(GatewayError::InvalidField(name));
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PolicyDecision {
    Allow,
    Deny {
        reason: String,
    },
    RequireApproval {
        approval_id: String,
        expires_at: u64,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ApprovalState {
    Pending,
    Approved,
    Denied,
    Expired,
    Invalidated,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ApprovalRecord {
    pub subject_id: String,
    pub session_id: String,
    pub turn_id: String,
    pub plugin_id: String,
    pub plugin_version: String,
    pub capability: String,
    pub action: String,
    pub parameter_digest: String,
    pub permissions: BTreeSet<String>,
    pub risk: RiskLevel,
    pub policy_version: String,
    pub expires_at: u64,
    pub state: ApprovalState,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ApprovalResponse {
    Approved,
    Denied,
}

#[derive(Debug, Error, Eq, PartialEq)]
pub enum GatewayError {
    #[error("required capability field is empty: {0}")]
    InvalidField(&'static str),
    #[error("capability permission is missing: {0}")]
    PermissionDenied(String),
    #[error("approval was not found: {0}")]
    ApprovalNotFound(String),
    #[error("approval request does not match the current capability request")]
    ApprovalBindingMismatch,
    #[error("approval has expired")]
    ApprovalExpired,
    #[error("approval is no longer pending")]
    ApprovalAlreadyResolved,
}
