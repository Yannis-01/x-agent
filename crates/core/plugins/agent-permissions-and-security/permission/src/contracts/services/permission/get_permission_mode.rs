//! 获取可用权限模式的 Cordis 适配。
use super::check_permission_extension_id::{
    check_permission_extension_id, permission_extension_error,
};
use super::extensions::*;
use crate::contracts::permission::*;
use cordis_plugin_sdk::{Context, ServiceRef};
use std::{collections::BTreeSet, sync::Arc};

/// Mode discovery backed by Cordis declarations.
pub struct CordisGetPermissionMode(pub Context);
impl GetPermissionMode for CordisGetPermissionMode {
    fn get_permission_modes(&self) -> PermissionFuture<'_, Vec<ModeDescriptor>> {
        Box::pin(async move {
            let mut result = Vec::new();
            let mut ids = BTreeSet::new();
            for service in discover_modes(&self.0)
                .await
                .map_err(|e| permission_extension_error(&e.to_string()))?
            {
                let descriptor = service
                    .call(|s, _| s.0.descriptor())
                    .map_err(|e| permission_extension_error(&e.to_string()))?;
                check_permission_extension_id(&mut ids, &descriptor.mode_id)?;
                result
                    .try_reserve(1)
                    .map_err(|e| permission_extension_error(&e.to_string()))?;
                result.push(descriptor);
            }
            Ok(result)
        })
    }
    fn get_permission_mode<'a>(
        &'a self,
        id: &'a str,
    ) -> PermissionFuture<'a, Arc<dyn PermissionMode>> {
        Box::pin(async move {
            let mut found = None;
            let mut ids = BTreeSet::new();
            for service in discover_modes(&self.0)
                .await
                .map_err(|_| PermissionError::ModeUnavailable(id.into()))?
            {
                let descriptor = service
                    .call(|s, _| s.0.descriptor())
                    .map_err(|_| PermissionError::ModeUnavailable(id.into()))?;
                check_permission_extension_id(&mut ids, &descriptor.mode_id)?;
                if descriptor.mode_id == id {
                    found = Some(Arc::new(CallableMode {
                        service,
                        descriptor,
                    }) as Arc<dyn PermissionMode>);
                }
            }
            found.ok_or_else(|| PermissionError::ModeUnavailable(id.into()))
        })
    }
}
struct CallableMode {
    service: ServiceRef<ModeService>,
    descriptor: ModeDescriptor,
}
impl PermissionMode for CallableMode {
    fn descriptor(&self) -> ModeDescriptor {
        self.descriptor.clone()
    }
    fn is_available<'a>(&'a self, session: &'a SessionSnapshot) -> PermissionFuture<'a, bool> {
        Box::pin(async move {
            self.service
                .call_async(|s, _| async move { s.0.is_available(session).await })
                .await
                .map_err(|_| PermissionError::ModeUnavailable(self.descriptor.mode_id.clone()))?
        })
    }
    fn confines_to_working_directories(&self) -> bool {
        self.service
            .call(|s, _| s.0.confines_to_working_directories())
            .unwrap_or(true)
    }
    fn evaluate_permission_mode<'a>(
        &'a self,
        eval: &'a Evaluation,
    ) -> PermissionFuture<'a, VoteWithReason> {
        Box::pin(async move {
            self.service
                .call_async(|s, _| async move { s.0.evaluate_permission_mode(eval).await })
                .await
                .map_err(|_| PermissionError::ModeUnavailable(self.descriptor.mode_id.clone()))?
        })
    }
    fn on_enter<'a>(
        &'a self,
        t: &'a ModeTransition,
        state: serde_json::Value,
    ) -> PermissionFuture<'a, serde_json::Value> {
        Box::pin(async move {
            self.service
                .call_async(|s, _| async move { s.0.on_enter(t, state).await })
                .await
                .map_err(|_| PermissionError::ModeUnavailable(self.descriptor.mode_id.clone()))?
        })
    }
    fn on_exit<'a>(
        &'a self,
        t: &'a ModeTransition,
        state: serde_json::Value,
    ) -> PermissionFuture<'a, serde_json::Value> {
        Box::pin(async move {
            self.service
                .call_async(|s, _| async move { s.0.on_exit(t, state).await })
                .await
                .map_err(|_| PermissionError::ModeUnavailable(self.descriptor.mode_id.clone()))?
        })
    }
}
