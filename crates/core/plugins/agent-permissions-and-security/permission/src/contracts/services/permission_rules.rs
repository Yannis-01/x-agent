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
}

pub use permission_contracts::EditPermissionRulesService;
