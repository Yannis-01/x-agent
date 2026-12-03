use super::*;
use crate::contracts::permission::{Evaluation, PermissionFuture};
use std::sync::Arc;

/// Whole-set rule data operations.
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
    /// Commit an idempotent authorization without restoring deleted grants on retry.
    fn grant_permission_rules(
        &self,
        scope: RuleScope,
        command_key: String,
        expected_revision: u64,
        rules: Vec<RuleSpec>,
    ) -> PermissionFuture<'_, RuleGrantReceipt>;
}

/// Replaceable atomic business backend.
pub trait RuleStore: Send + Sync {
    /// Read a complete persisted revision.
    fn load(&self, scope: RuleScope) -> PermissionFuture<'_, RuleSetView>;
    /// Compare revision and commit rules with grant receipts atomically.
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
