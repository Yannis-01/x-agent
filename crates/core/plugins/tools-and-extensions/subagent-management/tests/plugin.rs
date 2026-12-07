//! 生命周期：插件挂载后发布定义目录，退役后撤回。

use codeagent_plugin_subagent_management::{SubagentConfig, SubagentManagementPlugin};
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{PreparedPlugin, Runtime, ServiceVisibility};
use std::fs;
use subagent_management_contracts::SubagentCatalogService;
use tempfile::TempDir;
use tokio::runtime::Handle;

#[tokio::test]
async fn the_catalogue_is_published_while_mounted_and_withdrawn_on_dispose() {
    let user = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    fs::write(
        user.path().join("deployer.md"),
        "---\nname: deployer\ndescription: Deploys the service\n---\nYou deploy services.\n",
    )
    .unwrap();

    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let config = SubagentConfig::new(user.path(), project.path());
    let fiber = context
        .spawn(PreparedPlugin::prepare(SubagentManagementPlugin, config.clone()).unwrap())
        .await
        .unwrap();

    let published = || {
        context
            .reflect()
            .get::<SubagentCatalogService>(ServiceVisibility::Published)
            .unwrap()
    };
    let catalog = published().expect("the catalogue is published");
    let names: Vec<_> = catalog
        .list()
        .unwrap()
        .into_iter()
        .map(|agent| agent.name)
        .collect();
    assert!(names.contains(&"deployer".to_owned()));
    assert!(names.contains(&"general-purpose".to_owned()));
    assert_eq!(
        catalog.get("deployer").unwrap().system_prompt,
        "You deploy services."
    );

    fiber.dispose().await.unwrap();
    assert!(published().is_none());

    // 文件在两次挂载之间出现：目录每次查询都重新扫描，重新挂载后立即可见。
    fs::write(
        user.path().join("reviewer.md"),
        "---\nname: reviewer\n---\nYou review changes.\n",
    )
    .unwrap();
    let reloaded = context
        .spawn(PreparedPlugin::prepare(SubagentManagementPlugin, config).unwrap())
        .await
        .unwrap();
    assert_eq!(
        published().unwrap().get("reviewer").unwrap().system_prompt,
        "You review changes."
    );
    reloaded.dispose().await.unwrap();
}
