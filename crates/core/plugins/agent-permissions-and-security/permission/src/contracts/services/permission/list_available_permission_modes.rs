//! 可用权限模式查询的 Cordis 服务。
use crate::contracts::permission::{
    AvailablePermissionModes, ListAvailablePermissionModes, ListAvailablePermissionModesQuery,
    PermissionFuture,
};
use cordis_plugin_sdk::Service;
use std::sync::Arc;

/// 对外提供“列出当前可用权限模式”的服务。
pub struct ListAvailablePermissionModesService(Arc<dyn ListAvailablePermissionModes>);
impl ListAvailablePermissionModesService {
    /// 包装业务实现。
    pub fn new(backend: Arc<dyn ListAvailablePermissionModes>) -> Self {
        Self(backend)
    }
}
impl Service for ListAvailablePermissionModesService {
    const NAME: &'static str = "codeagent.permission.modes";
}
impl ListAvailablePermissionModes for ListAvailablePermissionModesService {
    fn list_available_permission_modes(
        &self,
        query: ListAvailablePermissionModesQuery,
    ) -> PermissionFuture<'_, AvailablePermissionModes> {
        self.0.list_available_permission_modes(query)
    }
}
