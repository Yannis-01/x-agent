//! 可选策略规则服务只提供建议。规则集在挂载前完整校验。

use codeagent_plugin_security_checks::{
    PolicyDecision, PolicyRule, PolicyRuleExt, PolicyRules, PolicyRulesPlugin, RiskLevel,
};
use cordis_plugin_sdk::{PreparedPlugin, Runtime};
use tokio::runtime::Handle;

#[tokio::test]
async fn policy_plugin_publishes_validated_advice_and_rejects_duplicate_rules() {
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let rule = PolicyRule {
        capability: "workspace.write".into(),
        maximum_risk_without_approval: RiskLevel::Medium,
        denied: false,
    };
    assert!(PreparedPlugin::prepare(PolicyRulesPlugin, vec![rule.clone(), rule.clone()]).is_err());
    assert!(context.reflect().get::<PolicyRules>(ServiceVisibility::Published).ok().flatten().is_err());

    let fiber = context
        .spawn(PreparedPlugin::prepare(PolicyRulesPlugin, vec![rule]).unwrap())
        .await
        .unwrap();

    let policies = context.reflect().get::<PolicyRules>(ServiceVisibility::Published).ok().flatten().unwrap();
    assert!(policies.is_active());
    assert_eq!(
        policies.recommend("workspace.write", RiskLevel::High),
        Some(PolicyDecision::RequireApproval)
    );
    assert_eq!(policies.recommend("unknown", RiskLevel::High), None);

    fiber.dispose().await.unwrap();
    assert!(!policies.is_active());
    assert!(context.reflect().get::<PolicyRules>(ServiceVisibility::Published).ok().flatten().is_err());
}

#[test]
fn public_rule_advice_uses_the_documented_extension_trait() {
    let rule = PolicyRule {
        capability: "workspace.read".into(),
        maximum_risk_without_approval: RiskLevel::Low,
        denied: false,
    };
    assert_eq!(rule.decide(RiskLevel::Low), Ok(PolicyDecision::Allow));
}
