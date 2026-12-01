use thiserror::Error;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum RiskLevel {
    Low,
    Medium,
    High,
    Critical,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PolicyDecision {
    Allow,
    RequireApproval,
    Deny,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PolicyRule {
    pub capability: String,
    pub maximum_risk_without_approval: RiskLevel,
    pub denied: bool,
}

#[derive(Debug, Error, Eq, PartialEq)]
pub enum PolicyError {
    #[error("policy capability cannot be blank")]
    BlankCapability,
}

impl PolicyRule {
    pub fn validate(&self) -> Result<(), PolicyError> {
        if self.capability.trim().is_empty() {
            return Err(PolicyError::BlankCapability);
        }
        Ok(())
    }
}
