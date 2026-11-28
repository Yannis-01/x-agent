use super::*;

#[test]
fn policy_rule_escalates_risk_and_honors_deny() {
    let rule = PolicyRule {
        capability: "filesystem.write".into(),
        maximum_risk_without_approval: RiskLevel::Medium,
        denied: false,
    };
    assert_eq!(rule.decide(RiskLevel::Low).unwrap(), PolicyDecision::Allow);
    assert_eq!(
        rule.decide(RiskLevel::High).unwrap(),
        PolicyDecision::RequireApproval
    );
    let denied = PolicyRule {
        denied: true,
        ..rule
    };
    assert_eq!(denied.decide(RiskLevel::Low).unwrap(), PolicyDecision::Deny);
}

#[test]
fn invalid_capability_is_rejected_by_both_public_rule_entries() {
    let rule = PolicyRule {
        capability: "".into(),
        maximum_risk_without_approval: RiskLevel::Critical,
        denied: false,
    };
    assert!(rule.decide(RiskLevel::Low).is_err());
    assert!(PreparedRules::new([rule]).is_err());
}
