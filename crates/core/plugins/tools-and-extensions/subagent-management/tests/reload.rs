//! `server.reload` 在子代理定义插件上的行为：重新扫描用户级、附加和项目级的定义
//! 目录，并报告没能加载的定义文件。

use codeagent_plugin_subagent_management::{
    AgentCatalog, SubagentConfig, SubagentManagementPlugin,
};
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{DispatchMode, EventRouting, PreparedPlugin, Runtime, ServiceVisibility};
use core_runtime_services::server_lifecycle::{
    ReloadPartResult, ReloadRequested, ReloadScope, ReloadType,
};
use std::path::Path;
use subagent_management_contracts::{AgentSource, SubagentCatalogService};
use tempfile::TempDir;
use tokio::runtime::Handle;

const FILE_SOURCES: [AgentSource; 3] = [
    AgentSource::Project,
    AgentSource::Additional,
    AgentSource::User,
];

fn write_agent(root: &Path, file: &str, name: &str) {
    std::fs::write(
        root.join(file),
        format!("---\nname: {name}\ndescription: {name} description\n---\nYou are {name}.\n"),
    )
    .unwrap();
}

#[test]
fn rescan_counts_file_definitions_and_reports_files_that_could_not_be_loaded() {
    let user = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    write_agent(user.path(), "deployer.md", "deployer");
    write_agent(project.path(), "reviewer.md", "reviewer");
    // 不是合法的 UTF-8 文本，读取时被跳过。
    std::fs::write(user.path().join("broken.md"), [0xFF_u8, 0xFE, 0xFD]).unwrap();
    let service = SubagentCatalogService::new(AgentCatalog::load(&SubagentConfig::new(
        user.path(),
        project.path(),
    )));

    // 内置定义随程序发布，不计入重载的结果。
    assert!(service.list().unwrap().len() > 2);
    let scan = service.rescan(&FILE_SOURCES).unwrap();
    assert_eq!(scan.found, ["deployer", "reviewer"]);
    assert_eq!(scan.skipped.len(), 1);
    assert_eq!(scan.skipped[0].0, "broken");
    assert!(!scan.skipped[0].1.is_empty());

    // 只统计用户级目录时，项目级的定义不在结果里。
    let scan = service.rescan(&[AgentSource::User]).unwrap();
    assert_eq!(scan.found, ["deployer"]);
    assert_eq!(scan.skipped.len(), 1);
}

#[tokio::test]
async fn the_listener_answers_the_agents_type_with_the_rescan() {
    let user = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    write_agent(user.path(), "deployer.md", "deployer");
    std::fs::write(user.path().join("broken.md"), [0xFF_u8, 0xFE, 0xFD]).unwrap();

    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let fiber = context
        .spawn(
            PreparedPlugin::prepare(
                SubagentManagementPlugin,
                SubagentConfig::new(user.path(), project.path()),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    assert!(
        context
            .reflect()
            .get::<SubagentCatalogService>(ServiceVisibility::Published)
            .unwrap()
            .is_some()
    );

    let results = reload(&runtime, ReloadType::Agents).await;
    assert_eq!(results.len(), 1, "exactly one participant answers agents");
    assert_eq!(results[0].success, 1, "{results:?}");
    assert_eq!(results[0].failed, 1, "{results:?}");
    assert_eq!(results[0].errors.len(), 1, "{results:?}");
    assert!(
        results[0].errors[0].starts_with("broken.md could not be loaded: "),
        "{results:?}"
    );

    for target in [
        ReloadType::Skills,
        ReloadType::Commands,
        ReloadType::Extensions,
        ReloadType::Mcp,
        ReloadType::Plugins,
    ] {
        assert!(
            reload(&runtime, target).await.is_empty(),
            "{target:?} is not answered by the subagent plugin"
        );
    }
    fiber.dispose().await.unwrap();
}

/// 像 Bootstrap 一样派发一次重载，返回订阅者的结果。
async fn reload(runtime: &Runtime, target: ReloadType) -> Vec<ReloadPartResult> {
    runtime
        .context()
        .with_event_routing(EventRouting::Broadcast)
        .events()
        .dispatch::<ReloadRequested>(
            DispatchMode::Parallel,
            ReloadRequested {
                reload_id: "reload-test".to_owned(),
                scope: ReloadScope::All,
                target,
                directory: None,
                workspace: None,
            },
        )
        .unwrap()
        .collect()
        .await
        .unwrap()
}
