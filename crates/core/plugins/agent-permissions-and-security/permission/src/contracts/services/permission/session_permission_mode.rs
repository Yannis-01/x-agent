//! Public mode-selection service.
use crate::contracts::permission::*;
use cordis_plugin_sdk::Service;
use std::sync::Arc;

/// Thin Cordis wrapper around session business operations.
pub struct SessionPermissionModeService(Arc<dyn ManageSessionPermissionMode>);

impl SessionPermissionModeService {
    /// Wrap the business port without exposing its raw backend.
    pub fn new(backend: Arc<dyn ManageSessionPermissionMode>) -> Self {
        Self(backend)
    }
}

impl Service for SessionPermissionModeService {
    const NAME: &'static str = "codeagent.permission.sessions";
}

impl ManageSessionPermissionMode for SessionPermissionModeService {
    fn set_session_permission_mode(
        &self,
        scope: EvaluationScope,
        mode: Option<String>,
    ) -> PermissionFuture<'_, SessionSnapshot> {
        self.0.set_session_permission_mode(scope, mode)
    }
    fn get_session_permission_mode(
        &self,
        scope: EvaluationScope,
    ) -> PermissionFuture<'_, SessionSnapshot> {
        self.0.get_session_permission_mode(scope)
    }
    fn restore_session_permission_mode(
        &self,
        scope: EvaluationScope,
    ) -> PermissionFuture<'_, SessionSnapshot> {
        self.0.restore_session_permission_mode(scope)
    }
    fn compare_and_set_session_permission_mode(
        &self,
        scope: EvaluationScope,
        revision: u64,
        mode: String,
        key: String,
    ) -> PermissionFuture<'_, ModeSelectionReceipt> {
        self.0
            .compare_and_set_session_permission_mode(scope, revision, mode, key)
    }
    fn remove_session_permission_mode(&self, scope: EvaluationScope) -> PermissionFuture<'_, ()> {
        self.0.remove_session_permission_mode(scope)
    }
}
