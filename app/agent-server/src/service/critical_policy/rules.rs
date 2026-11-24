//! 将可信规则插件转换为 Gateway 中只能收紧的约束。

use agent_capability_gateway::{CapabilityGateway, CapabilityRestriction, RiskLevel};
use agent_plugins_policy::{PolicyRules, RiskLevel as RuleRisk};

pub(super) fn tighten(gateway: &mut CapabilityGateway, rules: &PolicyRules) {
    for rule in rules.rules() {
        let restriction = if rule.denied {
            CapabilityRestriction::Deny
        } else {
            let limit = match rule.maximum_risk_without_approval {
                RuleRisk::Low => RiskLevel::Low,
                RuleRisk::Medium => RiskLevel::Medium,
                RuleRisk::High => RiskLevel::High,
                RuleRisk::Critical => RiskLevel::Critical,
            };
            CapabilityRestriction::ApprovalAbove(limit)
        };
        gateway.restrict_capability(&rule.capability, restriction);
    }
}
