//! 生命周期：插件挂载后发布插件管理服务，退役后撤回并拒绝操作。

use codeagent_plugin_plugin_management::{PluginConfig, PluginManagementPlugin};
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{PreparedPlugin, Runtime, ServiceVisibility};
use plugin_management_contracts::{PluginError, PluginListFilter, PluginManagementService};
use std::fs;

#[tokio::test]
async fn the_service_is_published_while_mounted_and_withdrawn_on_dispose() {
    let directory = tempfile::TempDir::new().unwrap();
    let project = directory.path().join("project");
    fs::create_dir_all(&project).unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let config = PluginConfig::new(directory.path().join("plugins"), &project);
    let fiber = context
        .spawn(PreparedPlugin::prepare(PluginManagementPlugin, config).unwrap())
        .await
        .unwrap();

    let published = || {
        context
            .reflect()
            .get::<PluginManagementService>(ServiceVisibility::Published)
            .unwrap()
    };
    let service = published().expect("the service is published");
    // 没有任何安装时，列表里只有内置插件。
    let listed = service
        .list(Some(&project), &PluginListFilter::default())
        .await
        .unwrap();
    assert_eq!(listed.len(), 12_usize);
    assert!(
        listed
            .iter()
            .all(|plugin| plugin.is_builtin && !plugin.enabled)
    );

    fiber.dispose().await.unwrap();
    assert!(published().is_none());

    // 调用方可能仍然持有服务的句柄：退役之后它拒绝操作。退役的清理在插件
    // 卸载时完成。
    let error = service
        .list(None, &PluginListFilter::default())
        .await
        .expect_err("a retired catalogue must refuse operations");
    assert!(matches!(error, PluginError::Unavailable(_)));
}
