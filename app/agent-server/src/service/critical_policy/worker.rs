//! 复核已验签、固定能力且权限为空的原生 Worker 路线。

use super::PolicyService;
use agent_contracts::{CallContext, ErrorCategory};
use agent_kernel::TextProviderIdentity;

impl PolicyService {
    pub(crate) fn authorize_verified_read_only_worker(
        &self,
        identity: &TextProviderIdentity,
        context: &CallContext,
    ) -> Result<(), ErrorCategory> {
        // 调用方只能从经签名、摘要和空权限验证的固定路线进入，无需注册共享权限。
        if !self.is_active() {
            return Err(ErrorCategory::Unavailable);
        }
        validate_worker_call_identity(identity, context)
    }
}

pub(crate) fn validate_worker_call_identity(
    identity: &TextProviderIdentity,
    context: &CallContext,
) -> Result<(), ErrorCategory> {
    if context
        .plugin_id
        .as_ref()
        .is_some_and(|id| id.as_str() != identity.plugin_id.as_ref())
        || context
            .plugin_version
            .as_ref()
            .is_some_and(|id| id.as_str() != identity.plugin_version.as_ref())
    {
        return Err(ErrorCategory::PermissionDenied);
    }
    Ok(())
}
