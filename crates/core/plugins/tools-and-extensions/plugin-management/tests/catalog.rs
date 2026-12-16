//! 配置模块没有挂载时，安装、卸载、市场和来源登记的各项操作。

use codeagent_plugin_plugin_management::{
    ComponentCatalogs, PluginCatalog, PluginConfig, SharedPluginCatalog,
};
use plugin_management_contracts::{
    AddMarketplaceRequest, BUILTIN_MARKETPLACE, InstallReport, InstallRequest, PluginError,
    PluginListFilter, PluginManagementService, PluginScope, PluginStatus, RemoveRequest,
    SetEnabledRequest, split_plugin_id,
};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

fn write(root: &Path, relative: &str, content: &str) {
    let path = root.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

const TEAM_MANIFEST: &str = r#"{
    "name": "team",
    "owner": {"name": "Platform"},
    "plugins": [
        {"name": "toolkit", "version": "1.0.0", "description": "The team toolkit"},
        {"name": "deployer", "version": "0.2.0", "dependencies": ["toolkit"]},
        {"name": "outsider", "version": "0.1.0", "dependencies": ["a@cycle"]}
    ]
}"#;

/// 一个名为 `team` 的本地市场，以及一个互相依赖的 `cycle` 市场。
fn marketplaces(root: &Path) -> PathBuf {
    let team = root.join("team");
    write(&team, ".cac-plugin/marketplace.json", TEAM_MANIFEST);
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
        "plugins/toolkit/commands/deploy.md",
        "---\ndescription: Deploy the service\n---\nDeploy.\n",
    );
    write(
        &team,
        "plugins/toolkit/agents/reviewer.md",
        "---\nname: reviewer\ndescription: Reviews changes\n---\nYou review changes.\n",
    );
    write(
        &team,
        "plugins/deployer/.cac-plugin/plugin.json",
        r#"{"name":"deployer","version":"0.2.0","dependencies":["toolkit"]}"#,
    );
    write(
        &team,
        "plugins/outsider/.cac-plugin/plugin.json",
        r#"{"name":"outsider","version":"0.1.0","dependencies":["a@cycle"]}"#,
    );
    let cycle = root.join("cycle");
    write(
        &cycle,
        ".cac-plugin/marketplace.json",
        r#"{"name":"cycle","owner":{"name":"Test"},"plugins":[{"name":"a"},{"name":"b"}]}"#,
    );
    write(
        &cycle,
        "plugins/a/.cac-plugin/plugin.json",
        r#"{"name":"a","dependencies":["b"]}"#,
    );
    write(
        &cycle,
        "plugins/b/.cac-plugin/plugin.json",
        r#"{"name":"b","dependencies":["a"]}"#,
    );
    team
}

struct Fixture {
    directory: tempfile::TempDir,
    project: PathBuf,
    service: PluginManagementService,
}

async fn fixture(catalogs: ComponentCatalogs) -> Fixture {
    let directory = tempfile::TempDir::new().unwrap();
    let project = directory.path().join("project");
    fs::create_dir_all(&project).unwrap();
    let team = marketplaces(directory.path());
    let config = PluginConfig {
        root: directory.path().join("root"),
        working_dir: project.to_path_buf(),
    };
    let service = PluginManagementService::new(SharedPluginCatalog(Arc::new(PluginCatalog::new(
        config, None, catalogs,
    ))));
    let added = service
        .add_marketplace(&AddMarketplaceRequest {
            source: team.to_string_lossy().into_owned(),
            directory: None,
        })
        .await
        .unwrap();
    assert_eq!(added.name, "team");
    assert!(!added.already_materialized);
    Fixture {
        directory,
        project,
        service,
    }
}

fn request(plugin_id: &str, scope: PluginScope, directory: Option<&Path>) -> InstallRequest {
    InstallRequest {
        plugin_id: plugin_id.to_owned(),
        marketplace: None,
        version: None,
        scope,
        directory: directory.map(Path::to_path_buf),
    }
}

async fn install(
    service: &PluginManagementService,
    plugin_id: &str,
    scope: PluginScope,
    directory: Option<&Path>,
) -> InstallReport {
    service
        .install(&request(plugin_id, scope, directory))
        .await
        .unwrap_or_else(|error| panic!("{plugin_id} must install: {error}"))
}

/// 列表里安装的插件（不含内置插件）的标识。
async fn installed(service: &PluginManagementService, directory: Option<&Path>) -> Vec<String> {
    let mut ids: Vec<String> = service
        .list(directory, &PluginListFilter::default())
        .await
        .unwrap()
        .into_iter()
        .filter(|plugin| !plugin.is_builtin)
        .map(|plugin| plugin.id)
        .collect();
    ids.sort();
    ids
}

#[tokio::test]
async fn a_local_marketplace_is_registered_and_listed() {
    let fixture = fixture(ComponentCatalogs::default()).await;

    let marketplaces = fixture.service.marketplaces().await.unwrap();
    assert_eq!(marketplaces.len(), 1);
    assert_eq!(marketplaces[0].name, "team");
    assert_eq!(marketplaces[0].source.source, "directory");
    assert!(!marketplaces[0].auto_update);

    let detail = fixture.service.marketplace("team").await.unwrap();
    let names: Vec<&str> = detail
        .plugins
        .iter()
        .map(|entry| entry.name.as_str())
        .collect();
    // 市场里的插件按清单里的顺序返回。
    assert_eq!(names, ["toolkit", "deployer", "outsider"]);
    assert_eq!(
        detail.owner.as_ref().map(|owner| owner.name()),
        Some("Platform")
    );

    let plugin = fixture
        .service
        .marketplace_plugin("team", "toolkit")
        .await
        .unwrap();
    assert_eq!(plugin.marketplace, "team");
    assert_eq!(plugin.entry.version.as_deref(), Some("1.0.0"));
    assert!(matches!(
        fixture.service.marketplace("missing").await,
        Err(PluginError::NotFound(_))
    ));
}

#[tokio::test]
async fn registering_the_same_marketplace_again_changes_nothing() {
    let fixture = fixture(ComponentCatalogs::default()).await;
    let source = fixture.directory.path().join("team");

    let again = fixture
        .service
        .add_marketplace(&AddMarketplaceRequest {
            source: source.to_string_lossy().into_owned(),
            directory: None,
        })
        .await
        .unwrap();

    assert!(again.already_materialized);
    assert_eq!(fixture.service.marketplaces().await.unwrap().len(), 1);
}

#[tokio::test]
async fn installing_copies_the_plugin_with_its_dependencies_and_enables_it() {
    let fixture = fixture(ComponentCatalogs::default()).await;

    let report = install(&fixture.service, "deployer", PluginScope::User, None).await;

    assert_eq!(report.id, "deployer@team");
    assert_eq!(report.version, "0.2.0");
    assert_eq!(report.previous_version, None);
    assert!(
        report
            .install_path
            .join(".cac-plugin/plugin.json")
            .is_file()
    );
    assert_eq!(
        installed(&fixture.service, None).await,
        ["deployer@team", "toolkit@team"]
    );
    let text = fs::read_to_string(
        fixture
            .directory
            .path()
            .join("root")
            .join("installed_plugins.json"),
    )
    .unwrap();
    let records: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(records["version"], serde_json::json!(2_u64));
    assert_eq!(
        records["plugins"]["deployer@team"][0]["installPath"],
        serde_json::to_value(&report.install_path).unwrap()
    );

    // 已经启用的依赖再次安装时不会重复写入。
    let again = install(&fixture.service, "deployer", PluginScope::User, None).await;
    assert_eq!(again.previous_version.as_deref(), Some("0.2.0"));

    let detail = fixture.service.detail("toolkit", None, None).await.unwrap();
    assert!(detail.installed.enabled);
    assert_eq!(detail.installed.status, PluginStatus::Enabled);
    assert_eq!(detail.installed.scope, PluginScope::User);
    assert_eq!(detail.description.as_deref(), Some("The team toolkit"));
    assert_eq!(detail.components.skills, ["review"]);
    assert_eq!(detail.components.commands, ["deploy"]);
    assert_eq!(detail.components.agents, ["reviewer"]);
    assert!(detail.installed.errors.is_empty());
    assert_eq!(
        split_plugin_id(&detail.installed.id),
        Some(("toolkit", "team"))
    );
}

#[tokio::test]
async fn installing_into_a_project_scope_binds_the_installation_to_that_project() {
    let fixture = fixture(ComponentCatalogs::default()).await;
    let other = fixture.directory.path().join("other");
    fs::create_dir_all(&other).unwrap();

    install(
        &fixture.service,
        "toolkit",
        PluginScope::Project,
        Some(&fixture.project),
    )
    .await;

    assert_eq!(
        installed(&fixture.service, Some(&fixture.project)).await,
        ["toolkit@team"]
    );
    assert!(installed(&fixture.service, Some(&other)).await.is_empty());
    let detail = fixture
        .service
        .detail("toolkit@team", None, Some(&fixture.project))
        .await
        .unwrap();
    assert_eq!(detail.installed.scope, PluginScope::Project);
    assert_eq!(
        detail.installed.project_path.as_deref(),
        Some(fixture.project.as_path())
    );

    assert!(matches!(
        fixture.service.install(&request("toolkit", PluginScope::Local, Some(&fixture.directory.path().join("missing")))).await,
        Err(PluginError::Invalid(ref field, _)) if field == "directory"
    ));
}

#[tokio::test]
async fn removing_uninstalls_one_scope_and_keeps_the_others() {
    let fixture = fixture(ComponentCatalogs::default()).await;
    install(&fixture.service, "toolkit", PluginScope::User, None).await;
    install(
        &fixture.service,
        "toolkit",
        PluginScope::Local,
        Some(&fixture.project),
    )
    .await;

    let removed = fixture
        .service
        .remove(&RemoveRequest {
            plugin_id: "toolkit@team".to_owned(),
            scope: Some(PluginScope::Local),
            keep_data: true,
            directory: Some(fixture.project.clone()),
        })
        .await
        .unwrap();

    // 版本目录还被用户级的安装使用，因此保留。
    assert_eq!(removed.removed_path, None);
    assert!(removed.kept_data);
    let remaining = fixture
        .service
        .detail("toolkit", None, Some(&fixture.project))
        .await
        .unwrap();
    assert_eq!(remaining.installed.scope, PluginScope::User);

    // 没有给出范围时卸载生效的那一份。
    let removed = fixture
        .service
        .remove(&RemoveRequest {
            plugin_id: "toolkit".to_owned(),
            scope: None,
            keep_data: false,
            directory: None,
        })
        .await
        .unwrap();
    assert_eq!(removed.scope, PluginScope::User);
    assert!(
        removed
            .removed_path
            .as_deref()
            .is_some_and(|path| path.join(".orphaned").is_file())
    );
    assert!(installed(&fixture.service, None).await.is_empty());
    assert!(
        fixture
            .directory
            .path()
            .join("root")
            .join("cache")
            .join("team")
            .join("toolkit")
            .join("1.0.0")
            .exists()
    );
}

#[tokio::test]
async fn requests_that_cannot_be_satisfied_are_rejected_with_a_reason() {
    let fixture = fixture(ComponentCatalogs::default()).await;

    for (plugin_id, expected) in [("missing", "not_found"), ("toolkit@nowhere", "not_found")] {
        let error = fixture
            .service
            .install(&request(plugin_id, PluginScope::User, None))
            .await
            .unwrap_err();
        assert!(
            matches!(error, PluginError::NotFound(_)),
            "{plugin_id}: {error}"
        );
        assert_eq!(expected, "not_found");
    }
    assert!(matches!(
        fixture
            .service
            .install(&request("toolkit", PluginScope::Managed, None))
            .await,
        Err(PluginError::Invalid(ref field, _)) if field == "scope"
    ));
    let error = fixture
        .service
        .install(&InstallRequest {
            plugin_id: "toolkit".to_owned(),
            marketplace: None,
            version: Some("9.9.9".to_owned()),
            scope: PluginScope::User,
            directory: None,
        })
        .await
        .unwrap_err();
    assert!(matches!(error, PluginError::Invalid(ref field, _) if field == "version"));
    assert!(matches!(
        fixture
            .service
            .remove(&RemoveRequest {
                plugin_id: format!("typescript-lsp@{BUILTIN_MARKETPLACE}"),
                scope: None,
                keep_data: false,
                directory: None,
            })
            .await,
        Err(PluginError::Unsupported(_))
    ));
}

#[tokio::test]
async fn dependency_rules_are_enforced() {
    let fixture = fixture(ComponentCatalogs::default()).await;
    let cycle = fixture.directory.path().join("cycle");
    fixture
        .service
        .add_marketplace(&AddMarketplaceRequest {
            source: cycle.to_string_lossy().into_owned(),
            directory: None,
        })
        .await
        .unwrap();

    let error = fixture
        .service
        .install(&request("a@cycle", PluginScope::User, None))
        .await
        .unwrap_err();
    assert!(
        matches!(error, PluginError::Conflict(ref reason) if reason.contains("circular")),
        "{error}"
    );

    let error = fixture
        .service
        .install(&request("outsider", PluginScope::User, None))
        .await
        .unwrap_err();
    assert!(matches!(error, PluginError::PermissionDenied(_)), "{error}");
}

#[tokio::test]
async fn an_ambiguous_name_needs_the_marketplace() {
    let fixture = fixture(ComponentCatalogs::default()).await;
    write(
        &fixture.directory.path().join("twin"),
        ".cac-plugin/marketplace.json",
        r#"{"name":"twin","owner":{"name":"Test"},"plugins":[{"name":"toolkit"}]}"#,
    );
    write(
        &fixture.directory.path().join("twin"),
        "plugins/toolkit/.cac-plugin/plugin.json",
        r#"{"name":"toolkit"}"#,
    );
    fixture
        .service
        .add_marketplace(&AddMarketplaceRequest {
            source: fixture
                .directory
                .path()
                .join("twin")
                .to_string_lossy()
                .into_owned(),
            directory: None,
        })
        .await
        .unwrap();

    let error = fixture
        .service
        .install(&request("toolkit", PluginScope::User, None))
        .await
        .unwrap_err();
    assert!(matches!(error, PluginError::Invalid(ref field, _) if field == "pluginId"));
    let chosen = fixture
        .service
        .install(&InstallRequest {
            plugin_id: "toolkit".to_owned(),
            marketplace: Some("twin".to_owned()),
            version: None,
            scope: PluginScope::User,
            directory: None,
        })
        .await
        .unwrap();
    assert_eq!(chosen.id, "toolkit@twin");
}

#[tokio::test]
async fn removing_a_marketplace_uninstalls_its_plugins() {
    let fixture = fixture(ComponentCatalogs::default()).await;
    install(&fixture.service, "toolkit", PluginScope::User, None).await;
    install(
        &fixture.service,
        "toolkit",
        PluginScope::Project,
        Some(&fixture.project),
    )
    .await;
    let cycle = fixture.directory.path().join("cycle");
    fixture
        .service
        .add_marketplace(&AddMarketplaceRequest {
            source: cycle.to_string_lossy().into_owned(),
            directory: None,
        })
        .await
        .unwrap();

    let removed = fixture.service.remove_marketplace("team").await.unwrap();

    assert_eq!(removed.removed_plugins, ["toolkit@team"]);
    assert!(
        installed(&fixture.service, Some(&fixture.project))
            .await
            .is_empty()
    );
    assert!(
        !fixture
            .directory
            .path()
            .join("root")
            .join("marketplaces")
            .join("team")
            .exists()
    );
    assert_eq!(fixture.service.marketplaces().await.unwrap().len(), 1);
}

#[tokio::test]
async fn marketplaces_can_be_refreshed_and_flagged_for_auto_update() {
    let fixture = fixture(ComponentCatalogs::default()).await;
    let origin = fixture.directory.path().join("team");

    write(
        &origin,
        ".cac-plugin/marketplace.json",
        &TEAM_MANIFEST.replace("\"name\": \"toolkit\"", "\"name\": \"renamed\""),
    );
    let refreshed = fixture.service.refresh_marketplace("team").await.unwrap();
    assert!(refreshed.last_updated.is_some());
    let detail = fixture.service.marketplace("team").await.unwrap();
    let names: Vec<&str> = detail
        .plugins
        .iter()
        .map(|entry| entry.name.as_str())
        .collect();
    assert!(names.contains(&"renamed"));

    fixture
        .service
        .set_marketplace_auto_update("team", true)
        .await
        .unwrap();
    assert!(fixture.service.marketplaces().await.unwrap()[0].auto_update);
    assert!(
        fixture
            .directory
            .path()
            .join("root")
            .join("known_marketplaces.json")
            .is_file()
    );
}

#[tokio::test]
async fn builtin_plugins_are_listed_and_cannot_be_installed() {
    let fixture = fixture(ComponentCatalogs::default()).await;

    let listed = fixture
        .service
        .list(
            None,
            &PluginListFilter {
                builtin: Some(true),
                ..PluginListFilter::default()
            },
        )
        .await
        .unwrap();

    assert_eq!(listed.len(), 12);
    assert!(listed.iter().all(|plugin| {
        plugin.is_builtin
            && !plugin.enabled
            && plugin.scope == PluginScope::Managed
            && split_plugin_id(&plugin.id).is_some_and(|(_, market)| market == BUILTIN_MARKETPLACE)
    }));
    let detail = fixture
        .service
        .detail("gopls-lsp@builtin", None, None)
        .await
        .unwrap();
    assert!(detail.installed.is_builtin);
}

#[tokio::test]
async fn enabling_or_disabling_requires_the_configuration_module() {
    let fixture = fixture(ComponentCatalogs::default()).await;
    install(&fixture.service, "toolkit", PluginScope::User, None).await;

    let error = fixture
        .service
        .set_enabled(&SetEnabledRequest {
            plugin_id: "toolkit".to_owned(),
            enabled: false,
            directory: None,
        })
        .await
        .unwrap_err();

    assert!(matches!(error, PluginError::Unsupported(_)));
    // 没有启用状态的记录时，已安装的插件按启用处理。
    assert!(
        fixture
            .service
            .detail("toolkit", None, None)
            .await
            .unwrap()
            .installed
            .enabled
    );
}
