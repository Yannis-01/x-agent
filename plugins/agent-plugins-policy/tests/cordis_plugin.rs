//! 可选策略规则服务只提供建议。规则集在挂载前完整校验。

use agent_plugins_policy::{PolicyDecision, PolicyRule, PolicyRules, PolicyRulesPlugin, RiskLevel};
use cordis_kernel::{PreparedPlugin, Runtime};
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
    assert!(context.try_service::<PolicyRules>().is_err());

    let fiber = context
        .spawn(PreparedPlugin::prepare(PolicyRulesPlugin, vec![rule]).unwrap())
        .await
        .unwrap();

    let policies = context.try_service::<PolicyRules>().unwrap();
    assert!(policies.is_active());
    assert_eq!(
        policies.recommend("workspace.write", RiskLevel::High),
        Some(PolicyDecision::RequireApproval)
    );
    assert_eq!(policies.recommend("unknown", RiskLevel::High), None);

    fiber.dispose().await.unwrap();
    assert!(!policies.is_active());
    assert!(context.try_service::<PolicyRules>().is_err());
}
