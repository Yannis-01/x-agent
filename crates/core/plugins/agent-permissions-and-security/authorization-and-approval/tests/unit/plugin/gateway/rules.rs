use super::*;
use authorization_and_approval_contracts::services::{PolicyRules, PolicyRulesBackend};
use core_contracts::policy_advice::PolicyRule;
use std::{collections::BTreeSet, io};

struct Rules<const N: usize>([PolicyRule; N]);
impl<const N: usize> PolicyRulesBackend for Rules<N> {
    fn recommend(
        &self,
        _: &str,
        _: RuleRisk,
    ) -> Option<core_contracts::policy_advice::PolicyDecision> {
        None
    }
    fn rules(&self) -> &[PolicyRule] {
        &self.0
    }
    fn is_active(&self) -> bool {
        true
    }
}

#[test]
fn failed_publication_leaves_the_shared_gateway_unchanged() {
    let rules = PolicyRules::from_backend(Rules([PolicyRule {
        capability: "workspace.write".into(),
        maximum_risk_without_approval: RuleRisk::Low,
        denied: true,
    }]));
    let mut gateway = CapabilityGateway::default();
    let permissions = BTreeSet::from(["write".to_owned()]);
    gateway.register_permissions("plugin", permissions.clone());
    assert!(
        publish(&mut gateway, Some(&rules), || Err(io::Error::other(
            "generation retired"
        )))
        .is_err()
    );
    assert!(gateway.allows_approved_capability("plugin", "workspace.write", &permissions));
    publish(&mut gateway, Some(&rules), || Ok(())).unwrap();
    assert!(!gateway.allows_approved_capability("plugin", "workspace.write", &permissions));
}

#[test]
fn external_rule_sets_are_validated_before_publication_or_tightening() {
    let rule = PolicyRule {
        capability: "workspace.write".into(),
        maximum_risk_without_approval: RuleRisk::Low,
        denied: true,
    };
    let invalid = PolicyRules::from_backend(Rules([PolicyRule {
        capability: " ".into(),
        ..rule.clone()
    }]));
    let duplicates = PolicyRules::from_backend(Rules([
        rule.clone(),
        PolicyRule {
            denied: false,
            ..rule
        },
    ]));
    for rules in [&invalid, &duplicates] {
        let mut gateway = CapabilityGateway::default();
        let mut published = false;
        assert!(
            publish(&mut gateway, Some(rules), || {
                published = true;
                Ok(())
            })
            .is_err()
        );
        assert!(!published);
    }
}
