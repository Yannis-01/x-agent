use super::*;
use crate::contracts::permission::{Evaluation, PermissionFuture};
use std::sync::Arc;

/// 整套规则数据的读取和修改，按作用域区分。
/// 作用域带有会话 ID 时就是会话级规则：只按会话 ID 区分并保存在内存里，调用主体和工作区不参与，
/// 也不会写入规则存储。
pub trait RuleManagement: Send + Sync {
    /// Read current data.
    fn get_permission_rules(&self, scope: RuleScope) -> PermissionFuture<'_, RuleSetView>;
    /// Atomically apply a complete batch at the expected revision.
    fn update_permission_rules(
        &self,
        scope: RuleScope,
        expected_revision: u64,
        changes: Vec<RuleChange>,
    ) -> PermissionFuture<'_, u64>;
    /// Validate and republish persisted data.
    fn reload_permission_rules(
        &self,
        scope: RuleScope,
        expected_revision: u64,
    ) -> PermissionFuture<'_, u64>;
}

/// Replaceable atomic business backend.
pub trait RuleStore: Send + Sync {
    /// Read a complete persisted revision.
    fn load(&self, scope: RuleScope) -> PermissionFuture<'_, RuleSetView>;
    /// Compare revision and commit rules atomically.
    fn commit(
        &self,
        scope: RuleScope,
        expected_revision: u64,
        next: RuleSetView,
    ) -> PermissionFuture<'_, ()>;
}

/// Matching strategy; registration and lifetime belong to Cordis.
pub trait RuleMatcher: Send + Sync {
    /// Business name and compiled format.
    fn descriptor(&self) -> MatcherDescriptor;
    /// Validate and compile a rule without executing tools.
    fn compile<'a>(
        &'a self,
        spec: &'a RuleSpec,
    ) -> crate::contracts::permission::PermissionFuture<'a, CompiledRule>;
    /// Evaluate a compiled rule.
    fn evaluate<'a>(
        &'a self,
        rule: &'a CompiledRule,
        eval: &'a Evaluation,
    ) -> PermissionFuture<'a, bool>;
}

/// Business query view of available matchers.
pub trait GetPermissionRuleMatcher: Send + Sync {
    /// Resolve a matching capability.
    fn get_permission_rule_matcher<'a>(
        &'a self,
        id: &'a str,
    ) -> PermissionFuture<'a, Arc<dyn RuleMatcher>>;
}
