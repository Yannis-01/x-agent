pub use agent_contracts::capability::*;
use std::collections::BTreeSet;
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
pub(crate) trait RestrictionExt {
    fn stricter(self, other: Self) -> Self;
}
impl RestrictionExt for CapabilityRestriction {
    fn stricter(self, other: Self) -> Self {
        match (self, other) {
            (Self::ApprovalAbove(left), Self::ApprovalAbove(right)) => {
                Self::ApprovalAbove(left.min(right))
            }
            _ => Self::Deny,
        }
    }
}
