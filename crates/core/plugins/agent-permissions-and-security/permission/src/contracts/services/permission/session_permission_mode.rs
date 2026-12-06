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
        command: ModeSelection,
    ) -> PermissionFuture<'_, SessionSnapshot> {
        self.0.set_session_permission_mode(command)
    }
    fn get_session_permission_mode(
        &self,
        session_id: String,
    ) -> PermissionFuture<'_, SessionSnapshot> {
        self.0.get_session_permission_mode(session_id)
    }
    fn restore_session_permission_mode(
        &self,
        session_id: String,
    ) -> PermissionFuture<'_, SessionSnapshot> {
        self.0.restore_session_permission_mode(session_id)
    }
    fn remove_session_permission_modes(&self, session_id: String) -> PermissionFuture<'_, ()> {
        self.0.remove_session_permission_modes(session_id)
    }
}
