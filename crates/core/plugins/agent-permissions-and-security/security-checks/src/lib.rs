//! CodeAgent Policy 规则插件。
//!
//! 规则插件只计算建议决策，最终权限和审批由 Capability Gateway 强制执行。

mod plugin;
pub use plugin::{
    PolicyRules, PolicyRulesConfigError, PolicyRulesPlugin, PreparedRules, validate_rules,
};

pub use core_contracts::policy_advice::*;
pub trait PolicyRuleExt {
    fn decide(&self, risk: RiskLevel) -> Result<PolicyDecision, PolicyError>;
}
impl PolicyRuleExt for PolicyRule {
    /// 规则结果仅表示建议，调用方必须继续经过 Capability Gateway。
    fn decide(&self, risk: RiskLevel) -> Result<PolicyDecision, PolicyError> {
        self.validate()?;
        Ok(recommendation(self, risk))
    }
}

// Only PreparedRules, whose constructor validated the whole set, bypasses the
// single-rule validation step. This calculation is not a public entry point.
fn recommendation(rule: &PolicyRule, risk: RiskLevel) -> PolicyDecision {
    if rule.denied {
        PolicyDecision::Deny
    } else if risk <= rule.maximum_risk_without_approval {
        PolicyDecision::Allow
    } else {
        PolicyDecision::RequireApproval
    }
}
#[cfg(test)]
#[path = "../tests/unit/tests.rs"]
mod tests;

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory};
