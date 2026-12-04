//! Long-term authorization uses the same Cordis-owned extension declarations.
use crate::contracts::permission_approval::*;
use crate::contracts::services::permission_approval::extensions::declare_extension;
use cordis_plugin_sdk::{Context, Listener, ListenerOptions, PluginRunContext, ServiceRef};
use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex},
};

declare_extension!(
    EffectService,
    DiscoverEffects,
    crate::contracts::permission_approval::ApprovalEffectHandler,
    "codeagent.approval.effect",
    "codeagent.approval.discover_effects",
    provide_effect,
    discover_effects
);

/// Business view of currently callable authorization handlers.
pub struct CordisGetPermissionApprovalHandler(pub Context);
impl GetPermissionApprovalHandler for CordisGetPermissionApprovalHandler {
    fn get_permission_approval_handlers(
        &self,
    ) -> ApprovalFuture<'_, Vec<ApprovalEffectDescriptor>> {
        Box::pin(async move {
            let mut ids = BTreeSet::new();
            let mut result = Vec::new();
            for service in discover_effects(&self.0)
                .await
                .map_err(|_| ApprovalError::Unavailable)?
            {
                let descriptor = service
                    .call(|s, _| s.0.descriptor())
                    .map_err(|_| ApprovalError::Unavailable)?;
                if descriptor.handler_id.trim().is_empty()
                    || !ids.insert(descriptor.handler_id.clone())
                {
                    return Err(ApprovalError::InvalidRequest("ambiguous handler".into()));
                }
                result
                    .try_reserve(1)
                    .map_err(|_| ApprovalError::CapacityExceeded)?;
                result.push(descriptor);
            }
            Ok(result)
        })
    }
    fn get_permission_approval_handler<'a>(
        &'a self,
        id: &'a str,
    ) -> ApprovalFuture<'a, Arc<dyn ApprovalEffectHandler>> {
        Box::pin(async move {
            let mut found = None;
            let mut ids = BTreeSet::new();
            for service in discover_effects(&self.0)
                .await
                .map_err(|_| ApprovalError::Unavailable)?
            {
                let descriptor = service
                    .call(|s, _| s.0.descriptor())
                    .map_err(|_| ApprovalError::Unavailable)?;
                if descriptor.handler_id.trim().is_empty()
                    || !ids.insert(descriptor.handler_id.clone())
                {
                    return Err(ApprovalError::InvalidRequest("ambiguous handler".into()));
                }
                if descriptor.handler_id == id {
                    found = Some(Arc::new(CallableEffect {
                        service,
                        descriptor,
                    }) as Arc<dyn ApprovalEffectHandler>);
                }
            }
            found.ok_or(ApprovalError::Unavailable)
        })
    }
}
struct CallableEffect {
    service: ServiceRef<EffectService>,
    descriptor: ApprovalEffectDescriptor,
}
impl ApprovalEffectHandler for CallableEffect {
    fn descriptor(&self) -> ApprovalEffectDescriptor {
        self.descriptor.clone()
    }
    fn validate<'a>(
        &'a self,
        p: &'a AlwaysAuthorizationPlan,
        r: &'a CreateAskRequest,
    ) -> ApprovalFuture<'a, ValidatedEffectPlan> {
        Box::pin(async move {
            self.service
                .call_async(|s, _| async move { s.0.validate(p, r).await })
                .await
                .map_err(|_| ApprovalError::Unavailable)?
        })
    }
    fn apply<'a>(
        &'a self,
        id: String,
        p: &'a ValidatedEffectPlan,
        signal: EffectSignal,
    ) -> ApprovalFuture<'a, EffectApplyOutcome> {
        Box::pin(async move {
            match self
                .service
                .call_async(|s, _| async move { s.0.apply(id, p, signal).await })
                .await
            {
                Ok(result) => result,
                Err(_) => Ok(EffectApplyOutcome::NotApplied(
                    "handler unavailable before invocation".into(),
                )),
            }
        })
    }
}
