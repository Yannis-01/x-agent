//! 将可信规则插件转换为 Gateway 中只能收紧的约束。

use crate::{CapabilityGateway, CapabilityRestriction, RiskLevel};
use agent_contracts::policy_advice::RiskLevel as RuleRisk;
use agent_service_contracts::PolicyRules;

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

/// A rejected/cancelled publication must not leave an irreversible restriction.
pub(super) fn publish(
    gateway: &mut CapabilityGateway,
    rules: Option<&PolicyRules>,
    publish: impl FnOnce() -> std::io::Result<()>,
) -> std::io::Result<()> {
    let mut candidate = gateway.clone();
    if let Some(rules) = rules {
        tighten(&mut candidate, rules);
    }
    publish()?;
    *gateway = candidate;
    Ok(())
}

#[cfg(test)]
#[path = "../../tests/unit/plugin/rules.rs"]
mod tests;
