use super::*;
use agent_contracts::policy_advice::PolicyRule;
use agent_service_contracts::{PolicyRules, PolicyRulesBackend};
use std::{collections::BTreeSet, io};

struct Rules([PolicyRule; 1]);
impl PolicyRulesBackend for Rules {
    fn recommend(
        &self,
        _: &str,
        _: RuleRisk,
    ) -> Option<agent_contracts::policy_advice::PolicyDecision> {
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
