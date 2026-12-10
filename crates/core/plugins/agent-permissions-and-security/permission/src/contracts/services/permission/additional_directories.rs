//! 额外工作目录管理的 Cordis 服务。
use crate::contracts::permission::{
    AddAdditionalDirectory, AdditionalDirectory, ManageAdditionalDirectories, PermissionFuture,
    RemoveAdditionalDirectory,
};
use cordis_plugin_sdk::Service;
use std::{path::Path, sync::Arc};

/// 权限插件对外发布的额外工作目录管理服务。
pub struct AdditionalDirectoriesService(Arc<dyn ManageAdditionalDirectories>);

impl AdditionalDirectoriesService {
    /// 包装额外工作目录管理的业务实现。
    pub fn new(backend: Arc<dyn ManageAdditionalDirectories>) -> Self {
        Self(backend)
    }
}

impl Service for AdditionalDirectoriesService {
    const NAME: &'static str = "codeagent.permission.additional_directories";
}

impl ManageAdditionalDirectories for AdditionalDirectoriesService {
    fn list_additional_directories<'a>(
        &'a self,
        session_id: &'a str,
        directory: Option<&'a Path>,
    ) -> PermissionFuture<'a, Vec<AdditionalDirectory>> {
        self.0.list_additional_directories(session_id, directory)
    }
    fn add_additional_directory(
        &self,
        request: AddAdditionalDirectory,
    ) -> PermissionFuture<'_, Vec<AdditionalDirectory>> {
        self.0.add_additional_directory(request)
    }
    fn remove_additional_directory(
        &self,
        request: RemoveAdditionalDirectory,
    ) -> PermissionFuture<'_, Vec<AdditionalDirectory>> {
        self.0.remove_additional_directory(request)
    }
}
