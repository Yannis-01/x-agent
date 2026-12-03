//! 获取可选权限检查规则的 Cordis 适配。
use super::check_permission_extension_id::{
    check_permission_extension_id, permission_extension_error,
};
use super::extensions::*;
use crate::contracts::permission::*;
use cordis_plugin_sdk::{Context, ServiceRef};
use std::{collections::BTreeSet, sync::Arc};

/// Generic policy discovery with no rule dependency.
pub struct CordisGetPermissionCheckRules(pub Context);
impl GetPermissionCheckRules for CordisGetPermissionCheckRules {
    fn get_permission_check_rules(&self) -> PermissionFuture<'_, Vec<Arc<dyn PermissionPolicy>>> {
        Box::pin(async move {
            let mut result = Vec::new();
            let mut ids = BTreeSet::new();
            for service in discover_policies(&self.0)
                .await
                .map_err(|e| permission_extension_error(&e.to_string()))?
            {
                let descriptor = service
                    .call(|s, _| s.0.descriptor())
                    .map_err(|e| permission_extension_error(&e.to_string()))?;
                check_permission_extension_id(&mut ids, &descriptor.policy_id)?;
                result
                    .try_reserve(1)
                    .map_err(|e| permission_extension_error(&e.to_string()))?;
                result.push(Arc::new(CallablePolicy {
                    service,
                    descriptor,
                }) as Arc<dyn PermissionPolicy>);
            }
            Ok(result)
        })
    }
}
struct CallablePolicy {
    service: ServiceRef<PolicyContributionService>,
    descriptor: PolicyDescriptor,
}
struct CallableSnapshot {
    service: ServiceRef<PolicyContributionService>,
    inner: Arc<dyn PolicySnapshot>,
}
impl PermissionPolicy for CallablePolicy {
    fn descriptor(&self) -> PolicyDescriptor {
        self.descriptor.clone()
    }
    fn snapshot<'a>(
        &'a self,
        scope: &'a EvaluationScope,
    ) -> PermissionFuture<'a, Arc<dyn PolicySnapshot>> {
        Box::pin(async move {
            let inner = self
                .service
                .call_async(|s, _| async move { s.0.snapshot(scope).await })
                .await
                .map_err(|_| permission_extension_error(&self.descriptor.policy_id))??;
            Ok(Arc::new(CallableSnapshot {
                service: self.service.clone(),
                inner,
            }) as Arc<dyn PolicySnapshot>)
        })
    }
}
impl PolicySnapshot for CallableSnapshot {
    fn evaluate<'a>(&'a self, eval: &'a Evaluation) -> PermissionFuture<'a, VoteWithReason> {
        Box::pin(async move {
            self.service
                .call_async(|_, _| async move { self.inner.evaluate(eval).await })
                .await
                .map_err(|e| permission_extension_error(&e.to_string()))?
        })
    }
}
