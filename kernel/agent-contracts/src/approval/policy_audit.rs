//! 自动授权决策的脱敏持久审计输入。

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AutomaticPolicyDecision {
    Allow,
    Deny,
}

impl AutomaticPolicyDecision {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Deny => "deny",
        }
    }
}

pub struct PolicyEvaluationAudit<'a> {
    pub trace_id: &'a str,
    pub request_id: &'a str,
    pub subject_id: &'a str,
    pub session_id: &'a str,
    pub turn_id: &'a str,
    pub plugin_id: &'a str,
    pub plugin_version: &'a str,
    pub resource_digest: &'a str,
    pub binding_digest: &'a str,
    pub decision: AutomaticPolicyDecision,
    pub now: u64,
}
