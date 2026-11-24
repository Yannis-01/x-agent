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
