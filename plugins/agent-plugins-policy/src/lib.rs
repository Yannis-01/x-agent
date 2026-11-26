//! CodeAgent Policy 规则插件。
//!
//! 规则插件只计算建议决策，最终权限和审批由 Capability Gateway 强制执行。

mod plugin;
pub use plugin::{
    PolicyRules, PolicyRulesConfigError, PolicyRulesPlugin, PreparedRules, validate_rules,
};

pub use agent_contracts::policy_advice::*;
pub trait PolicyRuleExt {
    fn decide(&self, risk: RiskLevel) -> Result<PolicyDecision, PolicyError>;
    fn recommendation(&self, risk: RiskLevel) -> PolicyDecision;
}
impl PolicyRuleExt for PolicyRule {
    /// 规则结果仅表示建议，调用方必须继续经过 Capability Gateway。
    fn decide(&self, risk: RiskLevel) -> Result<PolicyDecision, PolicyError> {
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
