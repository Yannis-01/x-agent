//! 挂载配置插件后，插件的启用状态保存在设置文件里。

use codeagent_plugin_configuration_and_feature_flags::{SettingsPlugin, settings::SettingsPaths};
use codeagent_plugin_plugin_management::{PluginConfig, PluginManagementPlugin};
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{PreparedPlugin, Runtime, ServiceVisibility};
use plugin_management_contracts::{
    AddMarketplaceRequest, EnabledReport, InstallRequest, PluginError, PluginListFilter,
    PluginManagementService, PluginScope, RemoveRequest, SetEnabledRequest,
};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const TEAM_MANIFEST: &str = r#"{
    "name": "team",
    "owner": {"name": "Platform"},
    "plugins": [
        {"name": "toolkit"},
        {"name": "deployer", "dependencies": ["toolkit"]}
    ]
}"#;

fn write(root: &Path, relative: &str, content: &str) {
    let path = root.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

struct Mounted {
    directory: tempfile::TempDir,
    project: PathBuf,
    user_settings: PathBuf,
    service: Arc<PluginManagementService>,
}

/// 挂载配置插件和插件管理插件。配置插件的用户目录指向临时目录，测试不会
/// 写到真实的用户设置里。`user_settings` 是启动前写好的用户级设置。
async fn mount_with(user_settings: Option<Value>) -> Mounted {
    mount_with_files(user_settings, None).await
}

async fn mount_with_files(user_settings: Option<Value>, global_store: Option<&str>) -> Mounted {
    let directory = tempfile::TempDir::new().unwrap();
    let project = directory.path().join("project");
    fs::create_dir_all(&project).unwrap();
    let user_dir = directory.path().join("user").join(".cac");
    let team = directory.path().join("team");
    write(&team, ".cac-plugin/marketplace.json", TEAM_MANIFEST);
    write(
        &team,
        "plugins/toolkit/.cac-plugin/plugin.json",
        r#"{"name":"toolkit"}"#,
    );
    write(
        &team,
        "plugins/deployer/.cac-plugin/plugin.json",
        r#"{"name":"deployer","dependencies":["toolkit"]}"#,
    );
    if let Some(settings) = &user_settings {
        write(
            &user_dir,
            "settings.json",
            &serde_json::to_string_pretty(settings).unwrap(),
        );
    }

    if let Some(contents) = global_store {
        write(directory.path(), "user/.cac.json", contents);
    }
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let settings = PreparedPlugin::prepare(
        SettingsPlugin,
        Some(SettingsPaths {
            user_dir: user_dir.clone(),
            additional_dir: None,
            home_dir: directory.path().join("user"),
        }),
    )
    .expect("the settings plugin must prepare");
    context.spawn(settings).await.unwrap();
    let config = PluginConfig::new(directory.path().join("root"), &project);
    context
        .spawn(PreparedPlugin::prepare(PluginManagementPlugin, config).unwrap())
        .await
        .unwrap();
    let service = context
        .reflect()
        .get::<PluginManagementService>(ServiceVisibility::Published)
        .unwrap()
        .expect("the plugin management service is published");
    let user_settings = user_dir.join("settings.json");
    Mounted {
        directory,
        project,
        user_settings,
        service,
    }
}

fn team_request(team: &Path) -> AddMarketplaceRequest {
    AddMarketplaceRequest {
        source: team.to_string_lossy().into_owned(),
        directory: None,
    }
}

/// 像 [`mount_with`] 一样挂载，并登记示例市场 `team`。
async fn mounted() -> Mounted {
    let mounted = mount_with(None).await;
    let team = mounted.directory.path().join("team");
    mounted
        .service
        .add_marketplace(&team_request(&team))
        .await
        .unwrap();
    mounted
}

async fn install(mounted: &Mounted, plugin_id: &str, scope: PluginScope, directory: Option<&Path>) {
    mounted
        .service
        .install(&InstallRequest {
            plugin_id: plugin_id.to_owned(),
            marketplace: None,
            version: None,
            scope,
            directory: directory.map(Path::to_path_buf),
        })
        .await
        .unwrap();
}

fn read(path: &Path) -> Value {
    serde_json::from_str(&fs::read_to_string(path).unwrap())
        .unwrap_or_else(|error| panic!("{} must be valid JSON: {error}", path.display()))
}

async fn enabled_state(
    mounted: &Mounted,
    plugin_id: &str,
    directory: Option<&Path>,
) -> (bool, PluginScope) {
    mounted
        .service
        .list(directory, &PluginListFilter::default())
        .await
        .unwrap()
        .into_iter()
        .find(|plugin| plugin.id == plugin_id)
        .map(|plugin| (plugin.enabled, plugin.scope))
        .unwrap_or_else(|| panic!("{plugin_id} must be listed"))
}

#[tokio::test(flavor = "multi_thread")]
async fn installing_records_the_plugin_as_enabled_in_the_settings() {
    let mounted = mounted().await;

    install(&mounted, "deployer", PluginScope::User, None).await;

    let settings = read(&mounted.user_settings);
    assert_eq!(
        settings["enabledPlugins"]["deployer@team"],
        Value::Bool(true)
    );
    assert_eq!(
        settings["enabledPlugins"]["toolkit@team"],
        Value::Bool(true)
    );
    assert_eq!(
        enabled_state(&mounted, "toolkit@team", None).await,
        (true, PluginScope::User)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn disabling_writes_the_scope_of_the_installation_that_takes_effect() {
    let mounted = mounted().await;
    install(&mounted, "deployer", PluginScope::User, None).await;
    install(
        &mounted,
        "toolkit",
        PluginScope::Local,
        Some(&mounted.project),
    )
    .await;
    let local_settings = mounted.project.join(".cac").join("settings.local.json");
    assert_eq!(
        read(&local_settings)["enabledPlugins"]["toolkit@team"],
        Value::Bool(true)
    );

    let report = mounted
        .service
        .set_enabled(&SetEnabledRequest {
            plugin_id: "toolkit".to_owned(),
            enabled: false,
            directory: Some(mounted.project.clone()),
        })
        .await
        .unwrap();

    assert_eq!(
        report,
        EnabledReport {
            id: "toolkit@team".to_owned(),
            scope: PluginScope::Local,
            enabled: false,
            reverse_dependents: vec!["deployer@team".to_owned()],
        }
    );
    assert_eq!(
        read(&local_settings)["enabledPlugins"]["toolkit@team"],
        Value::Bool(false)
    );
    // 用户级的记录没有被改动。
    assert_eq!(
        read(&mounted.user_settings)["enabledPlugins"]["toolkit@team"],
        Value::Bool(true)
    );
    assert_eq!(
        enabled_state(&mounted, "toolkit@team", Some(&mounted.project)).await,
        (false, PluginScope::Local)
    );
    // 在别的项目里，生效的是用户级的那一份安装。
    let elsewhere = mounted.directory.path().join("elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();
    assert_eq!(
        enabled_state(&mounted, "toolkit@team", Some(&elsewhere)).await,
        (true, PluginScope::User)
    );

    // 重新启用时没有需要提醒的反向依赖。
    let report = mounted
        .service
        .set_enabled(&SetEnabledRequest {
            plugin_id: "toolkit".to_owned(),
            enabled: true,
            directory: Some(mounted.project.clone()),
        })
        .await
        .unwrap();
    assert!(report.reverse_dependents.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn uninstalling_removes_the_enabled_record_of_that_scope() {
    let mounted = mounted().await;
    install(
        &mounted,
        "toolkit",
        PluginScope::Local,
        Some(&mounted.project),
    )
    .await;
    let local_settings = mounted.project.join(".cac").join("settings.local.json");
    assert!(read(&local_settings).get("enabledPlugins").is_some());

    mounted
        .service
        .remove(&RemoveRequest {
            plugin_id: "toolkit".to_owned(),
            scope: None,
            keep_data: false,
            directory: Some(mounted.project.clone()),
        })
        .await
        .unwrap();

    // 这一层不再有任何插件的记录，字段被整个移除。
    assert!(read(&local_settings).get("enabledPlugins").is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn builtin_plugins_are_enabled_at_the_user_level() {
    let mounted = mounted().await;

    let report = mounted
        .service
        .set_enabled(&SetEnabledRequest {
            plugin_id: "gopls-lsp@builtin".to_owned(),
            enabled: true,
            directory: None,
        })
        .await
        .unwrap();

    assert_eq!(report.scope, PluginScope::User);
    assert_eq!(
        read(&mounted.user_settings)["enabledPlugins"]["gopls-lsp@builtin"],
        Value::Bool(true)
    );
    assert_eq!(
        enabled_state(&mounted, "gopls-lsp@builtin", None).await,
        (true, PluginScope::Managed)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn enabling_a_builtin_replaces_a_null_user_field() {
    let mounted = mount_with(Some(serde_json::json!({
        "enabledPlugins": null,
        "blockedMarketplaces": ["*/team"]
    })))
    .await;

    mounted
        .service
        .set_enabled(&SetEnabledRequest {
            plugin_id: "gopls-lsp@builtin".to_owned(),
            enabled: true,
            directory: None,
        })
        .await
        .unwrap();

    assert_eq!(
        read(&mounted.user_settings),
        serde_json::json!({
            "enabledPlugins": {"gopls-lsp@builtin": true},
            "blockedMarketplaces": ["*/team"]
        })
    );
    assert!(enabled_state(&mounted, "gopls-lsp@builtin", None).await.0);
}

#[tokio::test(flavor = "multi_thread")]
async fn installing_under_a_null_mask_keeps_other_inherited_plugins_masked() {
    let mounted = mount_with(Some(serde_json::json!({
        "enabledPlugins": {"gopls-lsp@builtin": true}
    })))
    .await;
    let team = mounted.directory.path().join("team");
    mounted
        .service
        .add_marketplace(&team_request(&team))
        .await
        .unwrap();
    // 使用尚未绑定的目录，确保第一次读取就包含项目和本地设置。
    let project = mounted.directory.path().join("masked");
    write(
        &project,
        ".cac/settings.json",
        r#"{"enabledPlugins":{"pyright-lsp@builtin":true}}"#,
    );
    let local = ".cac/settings.local.json";
    write(&project, local, r#"{"enabledPlugins":null}"#);
    for id in ["gopls-lsp@builtin", "pyright-lsp@builtin"] {
        assert!(!enabled_state(&mounted, id, Some(&project)).await.0);
    }

    install(&mounted, "toolkit", PluginScope::Local, Some(&project)).await;
    assert_eq!(
        read(&project.join(local))["enabledPlugins"],
        serde_json::json!({
            "gopls-lsp@builtin": null,
            "pyright-lsp@builtin": null,
            "toolkit@team": true
        })
    );
    for id in ["gopls-lsp@builtin", "pyright-lsp@builtin"] {
        assert!(!enabled_state(&mounted, id, Some(&project)).await.0);
    }

    mounted
        .service
        .remove(&RemoveRequest {
            plugin_id: "toolkit".to_owned(),
            scope: Some(PluginScope::Local),
            keep_data: false,
            directory: Some(project.clone()),
        })
        .await
        .unwrap();
    assert_eq!(
        read(&project.join(local))["enabledPlugins"],
        serde_json::json!({"gopls-lsp@builtin": null, "pyright-lsp@builtin": null})
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn editing_the_settings_by_other_means_takes_effect() {
    let mounted = mounted().await;
    install(&mounted, "toolkit", PluginScope::User, None).await;
    assert!(enabled_state(&mounted, "toolkit@team", None).await.0);

    // 模拟客户端直接改写设置文件里的启用状态。配置插件通过文件监听发现变化，
    // 需要一点时间。
    let mut settings = read(&mounted.user_settings);
    settings["enabledPlugins"]["toolkit@team"] = Value::Bool(false);
    fs::write(
        &mounted.user_settings,
        serde_json::to_string_pretty(&settings).unwrap(),
    )
    .unwrap();

    let mut enabled = true;
    for _ in 0..200_usize {
        enabled = enabled_state(&mounted, "toolkit@team", None).await.0;
        if !enabled {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(!enabled, "the settings change must be picked up");
}

/// 用户设置的黑名单里匹配的市场不能登记，也不会留下登记记录。
#[tokio::test(flavor = "multi_thread")]
async fn marketplaces_on_the_block_list_cannot_be_registered() {
    let mounted = mount_with(Some(serde_json::json!({
        "blockedMarketplaces": ["*/team"]
    })))
    .await;
    let team = mounted.directory.path().join("team");

    let error = mounted
        .service
        .add_marketplace(&team_request(&team))
        .await
        .unwrap_err();
    assert!(
        matches!(error, PluginError::PermissionDenied(_)),
        "{error:?}"
    );
    assert!(mounted.service.marketplaces().await.unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn unreadable_or_invalid_marketplace_policy_prevents_registration() {
    for (settings, global_store) in [
        (
            serde_json::json!({"blockedMarketplaces": ["*/team"]}),
            Some("{"),
        ),
        (
            serde_json::json!({"strictKnownMarketplaces": "other"}),
            None,
        ),
        (
            serde_json::json!({"blockedMarketplaces": {"path": "*/team"}}),
            None,
        ),
    ] {
        let mounted = mount_with_files(Some(settings), global_store).await;
        let team = mounted.directory.path().join("team");
        let error = mounted
            .service
            .add_marketplace(&team_request(&team))
            .await
            .unwrap_err();
        assert!(matches!(error, PluginError::Unavailable(_)), "{error:?}");
        assert!(mounted.service.marketplaces().await.unwrap().is_empty());
    }
}

/// 白名单非空时，只有与其中一项匹配的市场才能登记。
#[tokio::test(flavor = "multi_thread")]
async fn only_listed_marketplaces_can_be_registered() {
    // 只列了远程来源的白名单不会放行本地的市场。
    let mounted = mount_with(Some(serde_json::json!({
        "strictKnownMarketplaces": ["https://git.example.com/other/marketplace.git"]
    })))
    .await;
    let team = mounted.directory.path().join("team");
    let error = mounted
        .service
        .add_marketplace(&team_request(&team))
        .await
        .unwrap_err();
    assert!(
        matches!(error, PluginError::PermissionDenied(_)),
        "{error:?}"
    );
    drop(mounted);

    let mounted = mount_with(Some(serde_json::json!({
        "strictKnownMarketplaces": ["*/team"]
    })))
    .await;
    let team = mounted.directory.path().join("team");
    let added = mounted
        .service
        .add_marketplace(&team_request(&team))
        .await
        .unwrap();
    assert_eq!(added.name, "team");
}
