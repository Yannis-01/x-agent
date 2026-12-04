use super::BuiltinRuntime;
use codeagent_plugin_storage::{StorageConfig, StoragePlugin};
use cordis_rs::Service;
use core_contracts::PluginId;
use std::{io, sync::Arc};
use storage_contracts::services::StorageService;

/// 挂载基础存储服务；调用方自行指定路径与表结构，这里只提供技术默认配置。
pub(super) async fn mount(runtime: &mut BuiltinRuntime) -> io::Result<Arc<StorageService>> {
    let config = StorageConfig::default();
    config
        .validate()
        .map_err(|error| io::Error::other(error.to_string()))?;
    runtime
        .mount_service::<_, StorageService>(StoragePlugin, config)
        .await
}

pub(super) async fn retire(runtime: &mut BuiltinRuntime) -> io::Result<()> {
    runtime
        .unmount(&PluginId::from(StorageService::NAME))
        .await
        .map(|_| ())
}
