//! 将可信规则插件转换为 Gateway 中只能收紧的约束。

use crate::gateway::{CapabilityGateway, CapabilityRestriction, RiskLevel};
use authorization_and_approval_contracts::services::PolicyRules;
use core_contracts::policy_advice::RiskLevel as RuleRisk;

pub(super) fn tighten(
    gateway: &mut CapabilityGateway,
    rules: &[core_contracts::policy_advice::PolicyRule],
) {
    for rule in rules {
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
        // A public backend need not be the built-in validated producer. Snapshot
        // once so validation and application observe exactly the same rules.
        let rules = rules.rules().cloned().collect::<Vec<_>>();
        let mut capabilities = std::collections::BTreeSet::new();
        for rule in &rules {
            rule.validate().map_err(std::io::Error::other)?;
            if !capabilities.insert(&rule.capability) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "duplicate policy capability",
                ));
            }
        }
        tighten(&mut candidate, &rules);
    }
    publish()?;
    *gateway = candidate;
    Ok(())
}

#[cfg(test)]
#[path = "../../../tests/unit/plugin/gateway/rules.rs"]
mod tests;
