//! 规则建议服务；最终授权由能力网关决定。
use agent_contracts::policy_advice::{PolicyDecision, PolicyRule, RiskLevel};
use std::sync::Arc;
pub trait PolicyRulesBackend: Send + Sync + 'static {
    fn recommend(&self, capability: &str, risk: RiskLevel) -> Option<PolicyDecision>;
    fn rules(&self) -> &[PolicyRule];
    fn is_active(&self) -> bool;
}
pub struct PolicyRules(Arc<dyn PolicyRulesBackend>);
impl PolicyRules {
    pub fn from_backend(backend: impl PolicyRulesBackend) -> Self {
        Self(Arc::new(backend))
    }
    pub fn recommend(&self, capability: &str, risk: RiskLevel) -> Option<PolicyDecision> {
        self.0.recommend(capability, risk)
    }
    pub fn rules(&self) -> impl Iterator<Item = &PolicyRule> {
        self.0.rules().iter()
    }
    pub fn is_active(&self) -> bool {
        self.0.is_active()
    }
}
impl cordis_kernel::Service for PolicyRules {
    const NAME: &'static str = "codeagent.policy.rules";
}
