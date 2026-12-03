use crate::contracts::permission::{DecisionVote, EvaluationScope};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Rule scope uses the same evaluation identity.
pub type RuleScope = EvaluationScope;

/// 权限规则的来源。规则判断只区分“内置”和“用户”两类；用户类各来源合并使用，不按来源覆盖。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum PermissionRuleSource {
    /// 用户全局配置。
    UserSettings,
    /// 附加配置目录。
    AdditionalSettings,
    /// 项目配置。
    ProjectSettings,
    /// 项目本地配置。
    #[default]
    LocalSettings,
    /// 启动参数注入的配置。
    FlagSettings,
    /// 命令行参数。
    CliArg,
    /// 斜杠命令运行时添加。
    Command,
    /// 会话运行时添加。
    Session,
    /// 内置安全规则，不可被用户规则覆盖（拒绝类）。
    Builtin,
}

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

/// Replayable business grant receipt.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RuleGrantReceipt {
    /// Accepted command.
    pub command_key: String,
    /// Resulting data revision.
    pub revision: u64,
}

/// Data committed atomically by a rule backend.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct RuleSetView {
    /// Whole-set revision.
    pub revision: u64,
    /// Active business rules.
    pub rules: Vec<RuleSpec>,
    /// Grant command fingerprints and historical receipts.
    pub grants: Vec<(String, Vec<RuleSpec>, RuleGrantReceipt)>,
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
