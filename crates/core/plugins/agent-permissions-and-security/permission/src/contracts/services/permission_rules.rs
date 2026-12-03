//! Independently available rule-management service.
use crate::contracts::{permission::PermissionFuture, permission_rules::*};
use cordis_plugin_sdk::Service;
use std::sync::Arc;

/// Thin Cordis wrapper with no approval dependency.
pub struct RuleManagementService(Arc<dyn RuleManagement>);
impl RuleManagementService {
    /// Wrap the rule business port.
    pub fn new(backend: Arc<dyn RuleManagement>) -> Self {
        Self(backend)
    }
}
impl Service for RuleManagementService {
    const NAME: &'static str = "codeagent.permission.rules";
}
impl RuleManagement for RuleManagementService {
    fn get_permission_rules(&self, scope: RuleScope) -> PermissionFuture<'_, RuleSetView> {
        self.0.get_permission_rules(scope)
    }
    fn update_permission_rules(
        &self,
        scope: RuleScope,
        revision: u64,
        changes: Vec<RuleChange>,
    ) -> PermissionFuture<'_, u64> {
        self.0.update_permission_rules(scope, revision, changes)
    }
    fn reload_permission_rules(
        &self,
        scope: RuleScope,
        revision: u64,
    ) -> PermissionFuture<'_, u64> {
        self.0.reload_permission_rules(scope, revision)
    }
    fn grant_permission_rules(
        &self,
        scope: RuleScope,
        key: String,
        revision: u64,
        rules: Vec<RuleSpec>,
    ) -> PermissionFuture<'_, RuleGrantReceipt> {
        self.0.grant_permission_rules(scope, key, revision, rules)
    }
}

/// 对外提供规则查询、新增和删除的 Cordis 服务。
pub struct EditPermissionRulesService(Arc<dyn EditPermissionRules>);
impl EditPermissionRulesService {
    /// 包装规则增删查的业务实现。
    pub fn new(backend: Arc<dyn EditPermissionRules>) -> Self {
        Self(backend)
    }
}
impl Service for EditPermissionRulesService {
    const NAME: &'static str = "codeagent.permission.rule-editing";
}
impl EditPermissionRules for EditPermissionRulesService {
    fn add_permission_rule(
        &self,
        request: AddPermissionRuleRequest,
    ) -> crate::contracts::permission::PermissionFuture<'_, AddPermissionRuleReceipt> {
        self.0.add_permission_rule(request)
    }
    fn delete_permission_rule(
        &self,
        request: DeletePermissionRuleRequest,
    ) -> crate::contracts::permission::PermissionFuture<'_, bool> {
        self.0.delete_permission_rule(request)
    }
    fn list_permission_rules(
        &self,
        query: ListPermissionRulesQuery,
    ) -> crate::contracts::permission::PermissionFuture<'_, Vec<PermissionRuleItem>> {
        self.0.list_permission_rules(query)
    }
}
