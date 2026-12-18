//! `server.reload` 在插件管理上的行为：重新读取安装记录和启用状态，重新登记
//! 已启用插件携带的组件，并按作用域报告结果。

use codeagent_plugin_plugin_management::{
    ComponentCatalogs, PluginCatalog, PluginConfig, PluginManagementPlugin, SharedPluginCatalog,
};
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{DispatchMode, EventRouting, PreparedPlugin, Runtime, ServiceVisibility};
use core_runtime_services::server_lifecycle::{
    ReloadPartResult, ReloadRequested, ReloadScope, ReloadType,
};
use plugin_management_contracts::{
    AddMarketplaceRequest, InstallRequest, PluginError, PluginListFilter, PluginManagementService,
    PluginScope,
};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tempfile::TempDir;

fn write(root: &Path, relative: &str, content: &str) {
    let path = root.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

/// 一个名为 `team` 的本地市场，提供 `toolkit` 和依赖它的 `deployer`。
fn marketplace(root: &Path) -> PathBuf {
    let team = root.join("team");
    write(
        &team,
        ".cac-plugin/marketplace.json",
        r#"{
        "name": "team",
        "owner": {"name": "Platform"},
        "plugins": [
            {"name": "toolkit", "version": "1.0.0", "description": "The team toolkit"},
            {"name": "deployer", "version": "0.2.0", "dependencies": ["toolkit"]}
        ]
    }"#,
    );
    write(
        &team,
        "plugins/toolkit/.cac-plugin/plugin.json",
        r#"{"name":"toolkit","version":"1.0.0","description":"The team toolkit"}"#,
    );
    write(
        &team,
        "plugins/toolkit/skills/review/SKILL.md",
        "---\nname: review\ndescription: Review changes\n---\nReview the changes.\n",
    );
    write(
        &team,
        "plugins/deployer/.cac-plugin/plugin.json",
        r#"{"name":"deployer","version":"0.2.0","dependencies":["toolkit"]}"#,
    );
    team
}

struct Fixture {
    _directory: TempDir,
    project: PathBuf,
    catalog: Arc<PluginCatalog>,
    service: PluginManagementService,
}

/// 建好市场并登记它，还没有安装任何插件。
async fn fixture() -> Fixture {
    let directory = tempfile::tempdir().unwrap();
    let project = directory.path().join("project");
    fs::create_dir_all(&project).unwrap();
    let team = marketplace(directory.path());
    let config = PluginConfig::new(directory.path().join("root"), &project);
    let catalog = Arc::new(PluginCatalog::new(
        config,
        None,
        ComponentCatalogs::default(),
    ));
    let service = PluginManagementService::new(SharedPluginCatalog(Arc::clone(&catalog)));
    service
        .add_marketplace(&AddMarketplaceRequest {
            source: team.to_string_lossy().into_owned(),
            directory: None,
        })
        .await
        .unwrap();
    Fixture {
        _directory: directory,
        project,
        catalog,
        service,
    }
}

async fn install(
    service: &PluginManagementService,
    id: &str,
    scope: PluginScope,
    directory: Option<&Path>,
) {
    service
        .install(&InstallRequest {
            plugin_id: id.to_owned(),
            marketplace: None,
            version: None,
            scope,
            directory: directory.map(Path::to_path_buf),
        })
        .await
        .unwrap_or_else(|error| panic!("{id} must install: {error}"));
}

#[tokio::test]
async fn reload_counts_the_enabled_installs_in_the_requested_scope() {
    let fixture = fixture().await;
    install(&fixture.service, "toolkit@team", PluginScope::User, None).await;
    install(
        &fixture.service,
        "deployer@team",
        PluginScope::Project,
        Some(&fixture.project),
    )
    .await;

    // `deployer` 依赖 `toolkit`，安装时把依赖也装进了项目范围：一共三份安装。
    let all = fixture.catalog.reload(ReloadScope::All).await.unwrap();
    assert_eq!(all.refreshed, 3, "{all:?}");
    assert_eq!(all.failed, 0, "{all:?}");
    assert!(all.errors.is_empty(), "{all:?}");

    // 作用域只决定统计哪些安装；登记本身总是处理全部安装。
    let user = fixture.catalog.reload(ReloadScope::User).await.unwrap();
    assert_eq!(user.refreshed, 1, "{user:?}");
    let project = fixture.catalog.reload(ReloadScope::Project).await.unwrap();
    assert_eq!(project.refreshed, 2, "{project:?}");
    assert!(
        fixture
            .service
            .list(Some(&fixture.project), &PluginListFilter::default())
            .await
            .unwrap()
            .len()
            >= 2
    );
}

#[tokio::test]
async fn reload_reports_a_plugin_whose_manifest_cannot_be_read() {
    let fixture = fixture().await;
    install(&fixture.service, "toolkit@team", PluginScope::User, None).await;
    let install_path = fixture
        .service
        .list(None, &PluginListFilter::default())
        .await
        .unwrap()
        .into_iter()
        .find(|plugin| plugin.id == "toolkit@team")
        .expect("the plugin is installed")
        .install_path;
    // 安装之后清单被改坏。
    fs::write(
        install_path.join(".cac-plugin").join("plugin.json"),
        "not json",
    )
    .unwrap();

    let reloaded = fixture.catalog.reload(ReloadScope::All).await.unwrap();
    assert_eq!(reloaded.refreshed, 0, "{reloaded:?}");
    assert_eq!(reloaded.failed, 1, "{reloaded:?}");
    assert_eq!(reloaded.errors.len(), 1, "{reloaded:?}");
    assert!(
        reloaded.errors[0].starts_with("toolkit@team: "),
        "{reloaded:?}"
    );
}

#[tokio::test]
async fn reload_refuses_a_retired_catalogue() {
    let fixture = fixture().await;
    fixture.catalog.retire().await;
    assert!(matches!(
        fixture.catalog.reload(ReloadScope::All).await,
        Err(PluginError::Unavailable(_))
    ));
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

#[tokio::test]
async fn the_listener_answers_the_plugins_type_with_the_registration() {
    let directory = tempfile::tempdir().unwrap();
    let project = directory.path().join("project");
    fs::create_dir_all(&project).unwrap();
    let team = marketplace(directory.path());
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let fiber = context
        .spawn(
            PreparedPlugin::prepare(
                PluginManagementPlugin,
                PluginConfig::new(directory.path().join("root"), &project),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let service = context
        .reflect()
        .get::<PluginManagementService>(ServiceVisibility::Published)
        .unwrap()
        .expect("the plugin management service is published");

    // 还没有安装任何插件。
    let results = reload(&runtime, ReloadType::Plugins).await;
    assert_eq!(results.len(), 1, "exactly one participant answers plugins");
    assert_eq!(results[0].success, 0, "{results:?}");
    assert_eq!(results[0].failed, 0, "{results:?}");

    service
        .add_marketplace(&AddMarketplaceRequest {
            source: team.to_string_lossy().into_owned(),
            directory: None,
        })
        .await
        .unwrap();
    install(&service, "toolkit@team", PluginScope::User, None).await;
    let results = reload(&runtime, ReloadType::Plugins).await;
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].success, 1, "{results:?}");
    assert_eq!(results[0].failed, 0, "{results:?}");

    for target in [
        ReloadType::Skills,
        ReloadType::Commands,
        ReloadType::Agents,
        ReloadType::Extensions,
        ReloadType::Mcp,
    ] {
        assert!(
            reload(&runtime, target).await.is_empty(),
            "{target:?} is not answered by the plugin manager"
        );
    }
    fiber.dispose().await.unwrap();
}

// ---------------------------------------------------------------------------
// 扩展失败进入重载报告
// ---------------------------------------------------------------------------

/// 按开关返回扩展失败的假后端。
#[derive(Clone)]
struct FailingBackend {
    failing: Arc<std::sync::atomic::AtomicBool>,
}

impl plugin_management_contracts::PluginExtensionBackend for FailingBackend {
    fn reconcile<'a>(
        &'a self,
        sources: &'a [plugin_management_contracts::PluginExtensionSource],
    ) -> plugin_management_contracts::PluginExtensionFuture<
        'a,
        plugin_management_contracts::PluginExtensionReport,
    > {
        let failing = self.failing.load(std::sync::atomic::Ordering::SeqCst);
        let count = sources.len() as u64;
        Box::pin(async move {
            let mut report = plugin_management_contracts::PluginExtensionReport {
                registered: count,
                ..Default::default()
            };
            if failing {
                report
                    .failures
                    .push(plugin_management_contracts::PluginExtensionFailure {
                        plugin_id:
                            "plugin-extension:toolkit@team:1.0.0:user:abc:extensions/broken.ts"
                                .to_owned(),
                        plugin: "toolkit".to_owned(),
                        version: "1.0.0".to_owned(),
                        marketplace: "team".to_owned(),
                        scope: "user".to_owned(),
                        file: "extensions/broken.ts".to_owned(),
                        stage: plugin_management_contracts::PluginExtensionStage::Load,
                        reason: "unit rejected the extension".to_owned(),
                    });
            }
            report
        })
    }
}

/// 与 [`fixture`] 相同，另外发布一个可按需失败的扩展服务。
async fn extension_fixture(
    failing: Arc<std::sync::atomic::AtomicBool>,
) -> (TempDir, Arc<PluginCatalog>, PluginManagementService) {
    let directory = tempfile::tempdir().unwrap();
    let project = directory.path().join("project");
    fs::create_dir_all(&project).unwrap();
    let team = marketplace(directory.path());
    let service = plugin_management_contracts::PluginExtensionService::new(FailingBackend {
        failing: Arc::clone(&failing),
    });
    let catalogs = ComponentCatalogs {
        extensions: Arc::new(tokio::sync::RwLock::new(Some(Arc::new(service)))),
        ..Default::default()
    };
    let config = PluginConfig::new(directory.path().join("root"), &project);
    let catalog = Arc::new(PluginCatalog::new(config, None, catalogs));
    let service = PluginManagementService::new(SharedPluginCatalog(Arc::clone(&catalog)));
    service
        .add_marketplace(&AddMarketplaceRequest {
            source: team.to_string_lossy().into_owned(),
            directory: None,
        })
        .await
        .unwrap();
    install(&service, "toolkit@team", PluginScope::User, None).await;
    (directory, catalog, service)
}

#[tokio::test]
async fn reload_reports_extension_failures() {
    let failing = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let (_directory, catalog, _service) = extension_fixture(Arc::clone(&failing)).await;

    let result = catalog.reload(ReloadScope::All).await.unwrap();
    assert_eq!(result.refreshed, 1);
    assert_eq!(result.extension_failed, 1);
    assert_eq!(result.extension_errors.len(), 1);
    assert!(
        result.extension_errors[0].contains("toolkit"),
        "{:?}",
        result.extension_errors
    );
    assert!(
        result.extension_errors[0].contains("extensions/broken.ts"),
        "{:?}",
        result.extension_errors
    );
    // 报告保留 stage、version 与 scope，便于定位多项目安装。
    let error = &result.extension_errors[0];
    assert!(error.contains("[load]"), "{error}");
    assert!(error.contains(":1.0.0:"), "{error}");
    assert!(error.contains(":user "), "{error}");
}

#[tokio::test]
async fn reload_reports_extension_failure_found_by_direct_registration() {
    // 安装阶段不失败，确保失败只来自直接登记路径。
    let failing = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (_directory, catalog, _service) = extension_fixture(Arc::clone(&failing)).await;
    failing.store(true, std::sync::atomic::Ordering::SeqCst);
    // 直接登记路径发现的失败只写入 pending，等待下一次重载汇报；这条路径不经过
    // 完整 reconcile，因此注册路径失效时本用例会失败。
    let service = plugin_management_contracts::PluginExtensionService::new(FailingBackend {
        failing: Arc::clone(&failing),
    });
    catalog.register_extension_service(Arc::new(service)).await;
    assert_eq!(
        catalog
            .last_extension_report()
            .map(|report| report.failures.len()),
        Some(1)
    );

    failing.store(false, std::sync::atomic::Ordering::SeqCst);
    let result = catalog.reload(ReloadScope::All).await.unwrap();
    assert_eq!(result.extension_failed, 1, "{:?}", result.extension_errors);
    assert!(
        result.extension_errors[0].contains("extensions/broken.ts"),
        "{:?}",
        result.extension_errors
    );
}
