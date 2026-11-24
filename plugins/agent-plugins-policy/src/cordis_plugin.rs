//! 将已校验的规则集发布为可选建议服务，保留 Gateway 的最终授权权威。

use crate::{PolicyDecision, PolicyError, PolicyRule, RiskLevel};
use cordis_kernel::{
    ApplyContext, GenerationCancellation, InjectSpec, Plugin, ResourceError, Service,
};
use std::{collections::BTreeMap, sync::Arc};
use thiserror::Error;

/// 已校验的可信建议规则，按能力名称精确匹配。
pub struct PolicyRules {
    rules: Arc<BTreeMap<String, PolicyRule>>,
    generation: Option<GenerationCancellation>,
}

impl PolicyRules {
    pub fn new(
        rules: impl IntoIterator<Item = PolicyRule>,
    ) -> Result<Self, PolicyRulesConfigError> {
        let mut validated = BTreeMap::new();
        for rule in rules {
            rule.validate()?;
            let capability = rule.capability.clone();
            if validated.insert(capability.clone(), rule).is_some() {
                return Err(PolicyRulesConfigError::DuplicateCapability(capability));
            }
        }
        Ok(Self {
            rules: Arc::new(validated),
            generation: None,
        })
    }

    /// 没有对应规则时交由 Gateway 的既定默认策略处理。
    pub fn recommend(&self, capability: &str, risk: RiskLevel) -> Option<PolicyDecision> {
        self.rules
            .get(capability)
            .map(|rule| rule.recommendation(risk))
    }

    /// 挂载方取得已通过校验的规则，转换为 Gateway 自己的附加约束。
    pub fn rules(&self) -> impl Iterator<Item = &PolicyRule> {
        self.rules.values()
    }

    /// 只有已发布且还未开始退役的规则代可接纳新的授权判断。
    pub fn is_active(&self) -> bool {
        self.generation
            .as_ref()
            .is_some_and(|generation| !generation.is_cancelled())
    }
}

impl Service for PolicyRules {
    const NAME: &'static str = "codeagent.policy.rules";
}

#[derive(Debug, Error, Eq, PartialEq)]
pub enum PolicyRulesConfigError {
    #[error(transparent)]
    Rule(#[from] PolicyError),
    #[error("duplicate policy rule for capability {0}")]
    DuplicateCapability(String),
}

/// 用显式配置构造规则集，应用时发布只读服务。
pub struct PolicyRulesPlugin;

impl Plugin for PolicyRulesPlugin {
    type Config = Vec<PolicyRule>;
    type Input = PolicyRules;
    type PrepareError = PolicyRulesConfigError;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        PolicyRules::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        PolicyRules::new(config)
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, context: ApplyContext, rules: &Self::Input) -> Result<(), ResourceError> {
        context.provide(Arc::new(PolicyRules {
            rules: rules.rules.clone(),
            generation: Some(context.cancellation()),
        }))?;
        Ok(())
    }
}
