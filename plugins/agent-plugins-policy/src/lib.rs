//! CodeAgent Policy 规则插件。
//!
//! 规则插件只计算建议决策，最终权限和审批由 Capability Gateway 强制执行。

mod cordis_plugin;
pub use cordis_plugin::{PolicyRules, PolicyRulesConfigError, PolicyRulesPlugin};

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

    /// 规则结果仅表示建议，调用方必须继续经过 Capability Gateway。
    pub fn decide(&self, risk: RiskLevel) -> Result<PolicyDecision, PolicyError> {
        self.validate()?;
        Ok(self.recommendation(risk))
    }

    fn recommendation(&self, risk: RiskLevel) -> PolicyDecision {
        if self.denied {
            PolicyDecision::Deny
        } else if risk <= self.maximum_risk_without_approval {
            PolicyDecision::Allow
        } else {
            PolicyDecision::RequireApproval
        }
    }
}

#[cfg(test)]
#[path = "../tests/unit/tests.rs"]
mod tests;
