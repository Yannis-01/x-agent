//! 审批风险解释的 Cordis 服务。
use crate::contracts::permission_approval::{ExplainPermission, PermissionExplainOutcome};
use codeagent_plugin_permission::contracts::permission::PermissionFuture;
use cordis_plugin_sdk::Service;
use std::sync::Arc;

/// 对外提供“审批风险解释”的服务。
pub struct ExplainPermissionService(Arc<dyn ExplainPermission>);
impl ExplainPermissionService {
    /// 包装业务实现。
    pub fn new(backend: Arc<dyn ExplainPermission>) -> Self {
        Self(backend)
    }
}

impl Service for ExplainPermissionService {
    const NAME: &'static str = "codeagent.permission.explain";
}

impl ExplainPermission for ExplainPermissionService {
    fn explain_permission<'a>(
        &'a self,
        request_id: &'a str,
    ) -> PermissionFuture<'a, PermissionExplainOutcome> {
        self.0.explain_permission(request_id)
    }
}
