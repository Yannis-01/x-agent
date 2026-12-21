use crate::contracts::permission::{DecisionVote, EvaluationScope};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Rule scope uses the same evaluation identity.
pub type RuleScope = EvaluationScope;

pub use permission_contracts::PermissionRuleSource;

/// One data-driven rule.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RuleSpec {
    /// Stable rule identifier.
    pub id: String,
    /// Referenced matching algorithm.
    pub matcher_id: String,
    /// Contribution when matched.
    pub behavior: DecisionVote,
    /// Algorithm-specific input.
    pub parameters: Value,
    /// 规则来源，默认为项目本地配置（“始终允许”写入的规则）。
    #[serde(default)]
    pub source: PermissionRuleSource,
}

/// A batch mutation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RuleChange {
    /// Insert a previously absent rule.
    Add(RuleSpec),
    /// Replace a present rule.
    Update(RuleSpec),
    /// Remove a present rule.
    Remove(String),
}

/// Data committed atomically by a rule backend.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct RuleSetView {
    /// Whole-set revision.
    pub revision: u64,
    /// Active business rules.
    pub rules: Vec<RuleSpec>,
}

/// Algorithm identity and supported compiled representation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MatcherDescriptor {
    /// Stable business name.
    pub matcher_id: String,
    /// Supported compiled format.
    pub compiled_schema: String,
}

/// Business compilation output.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CompiledRule {
    /// Original immutable rule.
    pub spec: RuleSpec,
    /// Format needed for evaluation.
    pub compiled_schema: String,
    /// Validated algorithm-specific data.
    pub payload: Value,
}
