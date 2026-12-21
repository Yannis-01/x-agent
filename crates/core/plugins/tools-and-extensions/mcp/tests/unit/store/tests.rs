//! 经配置插件读写全局状态文件，以及项目文件和内存登记的读写。

use super::*;
#[path = "../../support/settings.rs"]
mod settings;
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{Runtime, ServiceVisibility};
use tokio::runtime::Handle;

fn stdio(command: &str) -> Value {
    serde_json::json!({ "type": "stdio", "command": command })
}

fn read(path: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(path).unwrap())
        .unwrap_or_else(|error| panic!("{} must be valid JSON: {error}", path.display()))
}

/// 一个挂载了配置插件的存取实现，以及让插件继续运行所需的句柄。
struct Mounted {
    _runtime: Runtime,
    home: settings::Home,
    store: LocalConfigStore,
}

/// 挂载真实的配置插件，它的主目录在临时目录里。`global_store` 是启动前写好的
/// 全局状态文件的正文，用来模拟已有的配置。
async fn mount_store(directory: &Path, global_store: Option<&str>) -> Mounted {
    mount_store_with_settings(directory, global_store, None).await
}

async fn mount_store_with_settings(
    directory: &Path,
    global_store: Option<&str>,
    user_settings: Option<&str>,
) -> Mounted {
    let runtime = Runtime::new(Handle::current());
    let home = settings::Home::new();
    if let Some(text) = global_store {
        std::fs::write(&home.global_store, text).unwrap();
    }
    if let Some(text) = user_settings {
        home.write_user_settings(text);
    }
    home.mount(&runtime.context()).await;
    let context = runtime.context();
    let registry = context
        .reflect()
        .get::<ConfigSchemaRegistry>(ServiceVisibility::Published)
        .unwrap()
        .expect("the settings registry is published");
    let provider = context
        .reflect()
        .get::<SettingsProvider>(ServiceVisibility::Published)
        .unwrap()
        .expect("the settings provider is published");
    let writer = context
        .reflect()
        .get::<SettingsWriter>(ServiceVisibility::Published)
        .unwrap()
        .expect("the settings writer is published");
    ProviderSettings::register(&registry).unwrap();
    let settings = ProviderSettings::new(
        (*provider).clone(),
        (*writer).clone(),
        directory,
        Some(home.global_store.clone()),
    );
    Mounted {
        _runtime: runtime,
        home,
        store: LocalConfigStore::new(directory, Some(settings)),
    }
}

/// `name` 对应的来源。
fn source(loaded: &LoadedConfig, scope: McpScope) -> &SourceServers {
    loaded
        .sources
        .iter()
        .find(|source| source.scope == scope)
        .unwrap_or_else(|| panic!("{scope:?} must be listed"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn loads_sources_from_the_lowest_to_the_highest_priority() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(
        directory.path().join(".mcp.json"),
        serde_json::json!({
            "mcpServers": { "project": stdio("project"), "shared": stdio("from-project") }
        })
        .to_string(),
    )
    .unwrap();
    let mounted = mount_store(directory.path(), None).await;

    let loaded = mounted.store.load().await.unwrap();
    let scopes: Vec<McpScope> = loaded.sources.iter().map(|source| source.scope).collect();
    assert_eq!(
        scopes,
        vec![
            McpScope::User,
            McpScope::Project,
            McpScope::Local,
            McpScope::Dynamic
        ]
    );
    let project = source(&loaded, McpScope::Project);
    assert_eq!(project.servers.len(), 2);
    assert!(project.config_path.as_deref().is_some_and(|path| {
        codeagent_extension_assets::same_path(Path::new(path), &directory.path().join(".mcp.json"))
    }));
    assert!(source(&loaded, McpScope::User).servers.is_empty());
    assert!(source(&loaded, McpScope::Local).servers.is_empty());
    assert!(loaded.policy.approve_all_project);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn user_servers_come_from_the_global_state_file() {
    let directory = tempfile::tempdir().unwrap();
    // 这个文件里还有其他功能的字段。
    let mounted = mount_store(
        directory.path(),
        Some(r#"{"numStartups": 7, "mcpServers": {"user": {"type": "stdio", "command": "user"}}}"#),
    )
    .await;

    let loaded = mounted.store.load().await.unwrap();
    let user = source(&loaded, McpScope::User);
    assert_eq!(user.servers.len(), 1);
    assert!(user.servers.contains_key("user"));
    assert_eq!(
        user.config_path.as_deref(),
        Some(mounted.home.shown().as_str())
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn writing_the_global_store_keeps_its_other_fields() {
    let directory = tempfile::tempdir().unwrap();
    let mounted = mount_store(
        directory.path(),
        Some(r#"{"numStartups": 7, "projects": {"a": {}}}"#),
    )
    .await;

    mounted
        .store
        .set_server(WritableScope::User, "new", Some(&stdio("new")))
        .await
        .unwrap();
    let value = read(&mounted.home.global_store);
    assert_eq!(value["numStartups"], 7_i64);
    assert_eq!(value["projects"], serde_json::json!({ "a": {} }));
    assert_eq!(value["mcpServers"]["new"]["command"], "new");

    mounted
        .store
        .set_server(WritableScope::User, "new", None)
        .await
        .unwrap();
    let value = read(&mounted.home.global_store);
    assert_eq!(value["numStartups"], 7_i64);
    assert_eq!(value["projects"], serde_json::json!({ "a": {} }));
    assert_eq!(value["mcpServers"], serde_json::json!({}));

    // 临时文件不留在目录里。
    let leftovers: Vec<_> = std::fs::read_dir(mounted.home.global_store.parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.contains(".tmp"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_missing_global_store_starts_empty_and_is_created_on_write() {
    let directory = tempfile::tempdir().unwrap();
    let mounted = mount_store(directory.path(), None).await;

    let loaded = mounted.store.load().await.unwrap();
    assert!(source(&loaded, McpScope::User).servers.is_empty());

    mounted
        .store
        .set_server(WritableScope::User, "first", Some(&stdio("first")))
        .await
        .unwrap();
    let value = read(&mounted.home.global_store);
    assert_eq!(
        value["mcpServers"],
        serde_json::json!({ "first": stdio("first") })
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_broken_global_store_is_reported_with_its_location() {
    let directory = tempfile::tempdir().unwrap();
    let mounted = mount_store(directory.path(), Some("{ not json")).await;
    let error = mounted.store.load().await.unwrap_err();
    assert!(
        matches!(error, McpError::Invalid(ref message) if message.contains(".cac.json") && message.contains("cannot be read")),
        "{error:?}"
    );
    // 配置有问题时不覆盖这个文件。
    assert!(
        mounted
            .store
            .set_server(WritableScope::User, "new", Some(&stdio("new")))
            .await
            .is_err()
    );
    assert_eq!(
        std::fs::read_to_string(&mounted.home.global_store).unwrap(),
        "{ not json"
    );
    drop(mounted);

    let mounted = mount_store(directory.path(), Some(r#"{"mcpServers": []}"#)).await;
    let error = mounted.store.load().await.unwrap_err();
    assert!(
        matches!(error, McpError::Invalid(ref message) if message.contains(".cac.json") && message.contains("Expected object")),
        "{error:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn local_servers_are_kept_under_the_working_directory_in_the_global_store() {
    let directory = tempfile::tempdir().unwrap();
    let mounted = mount_store(directory.path(), None).await;

    mounted
        .store
        .set_server(WritableScope::Local, "local", Some(&stdio("local")))
        .await
        .unwrap();
    let key = display_path(directory.path());
    let value = read(&mounted.home.global_store);
    assert_eq!(
        value["projects"][key.as_str()]["mcpServers"]["local"]["command"],
        "local"
    );
    // 用户级的位置没有被占用。
    assert!(value.get("mcpServers").is_none());

    let loaded = mounted.store.load().await.unwrap();
    let local = source(&loaded, McpScope::Local);
    assert_eq!(local.servers.len(), 1);
    assert_eq!(
        local.config_path.as_deref(),
        Some(mounted.home.shown().as_str())
    );

    mounted
        .store
        .set_server(WritableScope::Local, "local", None)
        .await
        .unwrap();
    let value = read(&mounted.home.global_store);
    assert!(
        value["projects"][key.as_str()]["mcpServers"]
            .get("local")
            .is_none()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn earlier_local_servers_in_the_settings_file_are_moved_into_the_global_store() {
    let directory = tempfile::tempdir().unwrap();
    let earlier = directory.path().join(".cac").join("settings.local.json");
    std::fs::create_dir_all(earlier.parent().unwrap()).unwrap();
    std::fs::write(
        &earlier,
        r#"{"mcpServers": {"old": {"type": "stdio", "command": "old"}}, "other": 1}"#,
    )
    .unwrap();
    let mounted = mount_store(directory.path(), None).await;
    let settings = mounted
        .store
        .settings
        .as_ref()
        .expect("the settings service is available");

    assert_eq!(settings.migrate_local_servers().await.unwrap(), 1);

    let key = display_path(directory.path());
    let value = read(&mounted.home.global_store);
    assert_eq!(
        value["projects"][key.as_str()]["mcpServers"]["old"]["command"],
        "old"
    );
    // 旧文件里的其他设置保持不变。
    let earlier: Value = read(&earlier);
    assert!(earlier.get("mcpServers").is_none());
    assert_eq!(earlier["other"], 1_i64);

    // 旧文件里已经没有服务器，再迁移时什么都不做。
    assert_eq!(settings.migrate_local_servers().await.unwrap(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_earlier_server_that_exists_in_the_new_location_is_not_overwritten() {
    let directory = tempfile::tempdir().unwrap();
    let earlier = directory.path().join(".cac").join("settings.local.json");
    std::fs::create_dir_all(earlier.parent().unwrap()).unwrap();
    std::fs::write(
        &earlier,
        r#"{"mcpServers": {"same": {"type": "stdio", "command": "old"}}}"#,
    )
    .unwrap();
    let mounted = mount_store(directory.path(), None).await;
    let settings = mounted
        .store
        .settings
        .as_ref()
        .expect("the settings service is available");
    mounted
        .store
        .set_server(WritableScope::Local, "same", Some(&stdio("new")))
        .await
        .unwrap();

    assert_eq!(settings.migrate_local_servers().await.unwrap(), 0);

    let key = display_path(directory.path());
    let value = read(&mounted.home.global_store);
    assert_eq!(
        value["projects"][key.as_str()]["mcpServers"]["same"]["command"],
        "new"
    );
    assert!(read(&earlier).get("mcpServers").is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn writes_the_project_file_without_touching_other_content() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join(".mcp.json");
    std::fs::write(
        &path,
        r#"{"mcpServers": {"old": {"type": "stdio", "command": "old"}}, "other": 1}"#,
    )
    .unwrap();
    let mounted = mount_store(directory.path(), None).await;
    let store = &mounted.store;

    store
        .set_server(WritableScope::Project, "new", Some(&stdio("new")))
        .await
        .unwrap();
    store
        .set_server(WritableScope::Project, "old", None)
        .await
        .unwrap();

    let text = std::fs::read_to_string(&path).unwrap();
    let value: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(value["other"], 1_i32);
    assert_eq!(value["mcpServers"].as_object().unwrap().len(), 1);
    assert!(value["mcpServers"].get("new").is_some());
    // 临时文件不留在目录里。
    let leftovers: Vec<_> = std::fs::read_dir(directory.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.contains(".tmp"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");

    let loaded = store.load().await.unwrap();
    assert_eq!(source(&loaded, McpScope::Project).servers.len(), 1);
}

#[tokio::test]
async fn dynamic_entries_live_only_in_memory() {
    let directory = tempfile::tempdir().unwrap();
    let store = LocalConfigStore::new(directory.path(), None);

    store.add_dynamic("ephemeral", stdio("ephemeral"));
    let loaded = store.load().await.unwrap();
    let dynamic = loaded.sources.last().unwrap();
    assert_eq!(dynamic.scope, McpScope::Dynamic);
    assert_eq!(dynamic.servers.len(), 1);
    assert!(!directory.path().join(".mcp.json").exists());

    store.remove_dynamic("ephemeral");
    let loaded = store.load().await.unwrap();
    assert!(loaded.sources.last().unwrap().servers.is_empty());
}

#[tokio::test]
async fn user_and_local_servers_need_the_settings_service() {
    let directory = tempfile::tempdir().unwrap();
    let store = LocalConfigStore::new(directory.path(), None);
    let error = store
        .set_server(WritableScope::User, "x", Some(&stdio("x")))
        .await
        .unwrap_err();
    assert!(matches!(error, McpError::Unsupported(_)));
    let error = store
        .set_server(WritableScope::Local, "x", Some(&stdio("x")))
        .await
        .unwrap_err();
    assert!(matches!(error, McpError::Unsupported(_)));
    for scope in [
        WritableScope::User,
        WritableScope::Local,
        WritableScope::Project,
    ] {
        let error = store
            .set_list(scope, ListKey::Disabled, &["x".to_owned()])
            .await
            .unwrap_err();
        assert!(matches!(error, McpError::Unsupported(_)), "{scope:?}");
    }
    // 没有配置插件时，既没有用户级也没有项目本地的来源。
    let loaded = store.load().await.unwrap();
    assert!(
        loaded
            .sources
            .iter()
            .all(|source| !matches!(source.scope, McpScope::User | McpScope::Local))
    );
}

#[tokio::test]
async fn unreadable_project_files_are_reported_not_hidden() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(directory.path().join(".mcp.json"), "{ not json").unwrap();
    let store = LocalConfigStore::new(directory.path(), None);
    let error = store.load().await.unwrap_err();
    assert!(matches!(error, McpError::Invalid(message) if message.contains("not valid JSON")));
}

/// SDV for project MCP configuration placement at the Git worktree root.
///
/// # Brief
/// - Start the store from a nested working directory.
/// - Read an existing root `.mcp.json` and write a new project entry.
/// - Verify both operations use the Git root instead of the nested directory.
#[tokio::test]
async fn sdv_project_mcp_configuration_uses_the_git_root() {
    let directory = tempfile::tempdir().unwrap();
    let repository = directory.path().join("repo");
    let nested = repository.join("src/deep");
    std::fs::create_dir_all(repository.join(".git")).unwrap();
    std::fs::create_dir_all(&nested).unwrap();
    let path = repository.join(".mcp.json");
    std::fs::write(
        &path,
        serde_json::json!({"mcpServers": {"root": stdio("root")}}).to_string(),
    )
    .unwrap();
    let store = LocalConfigStore::new(&nested, None);

    let loaded = store.load().await.unwrap();
    assert!(
        source(&loaded, McpScope::Project)
            .servers
            .contains_key("root")
    );
    store
        .set_server(WritableScope::Project, "added", Some(&stdio("added")))
        .await
        .unwrap();

    let written = read(&path);
    assert!(written["mcpServers"].get("root").is_some());
    assert!(written["mcpServers"].get("added").is_some());
    assert!(!nested.join(".mcp.json").exists());
}

/// OpenCode JSONC discovery is completely gated by settings, skips disabled servers, and records
/// the compatibility source as read-only provenance.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn opencode_sources_are_discovered_only_when_compatibility_is_enabled() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(
        directory.path().join("opencode.jsonc"),
        r#"{
          // compatibility MCP entries
          "mcp": {
            "enabled": {"type": "local", "command": ["node", "server.js"]},
            "disabled": {"type": "local", "command": ["ignored"], "enabled": false}
          }
        }"#,
    )
    .unwrap();
    let disabled = mount_store(directory.path(), None).await;
    assert!(
        disabled
            .store
            .load()
            .await
            .unwrap()
            .compat_sources
            .is_empty()
    );
    drop(disabled);

    let mounted =
        mount_store_with_settings(directory.path(), None, Some(r#"{"opencodeCompat": true}"#))
            .await;
    let loaded = mounted.store.load().await.unwrap();
    assert_eq!(loaded.compat_sources.len(), 1);
    assert_eq!(loaded.compat_sources[0].scope, McpScope::Project);
    assert!(loaded.compat_sources[0].servers.contains_key("enabled"));
    assert!(!loaded.compat_sources[0].servers.contains_key("disabled"));
}

/// SDV for isolation between malformed and valid OpenCode MCP files.
///
/// # Brief
/// - Place an invalid higher-priority OpenCode file beside a valid lower-priority file.
/// - Keep native MCP configuration readable and load the valid compatibility server.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sdv_malformed_opencode_file_does_not_break_other_mcp_sources() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(
        directory.path().join(".mcp.json"),
        serde_json::json!({"mcpServers": {"native": stdio("native")}}).to_string(),
    )
    .unwrap();
    std::fs::write(directory.path().join("opencode.json"), "{ not json").unwrap();
    std::fs::write(
        directory.path().join("opencode.jsonc"),
        serde_json::json!({
            "mcp": {"compat": {"type": "local", "command": ["compat"]}}
        })
        .to_string(),
    )
    .unwrap();
    let mounted =
        mount_store_with_settings(directory.path(), None, Some(r#"{"opencodeCompat": true}"#))
            .await;

    let loaded = mounted.store.load().await.unwrap();
    assert!(
        source(&loaded, McpScope::Project)
            .servers
            .contains_key("native")
    );
    assert_eq!(loaded.compat_sources.len(), 1);
    assert_eq!(loaded.compat_sources[0].scope, McpScope::Project);
    assert!(loaded.compat_sources[0].servers.contains_key("compat"));
}

#[test]
fn only_file_scopes_can_be_written() {
    assert_eq!(
        WritableScope::try_from(McpScope::User).unwrap(),
        WritableScope::User
    );
    assert_eq!(
        WritableScope::try_from(McpScope::Local).unwrap(),
        WritableScope::Local
    );
    assert_eq!(
        WritableScope::try_from(McpScope::Project).unwrap(),
        WritableScope::Project
    );
    for scope in [
        McpScope::Dynamic,
        McpScope::Enterprise,
        McpScope::Additional,
        McpScope::OpenCode,
    ] {
        let error: Result<WritableScope, McpError> = scope.try_into();
        assert!(matches!(error, Err(McpError::Unsupported(_))), "{scope:?}");
    }
}

/// UT for preserving the project/user scope of OpenCode configuration files.
///
/// # Brief
/// - Map project and user discovery markers independently.
/// - Keep OpenCode as origin metadata rather than replacing the effective scope.
#[test]
fn ut_opencode_sources_keep_project_and_user_scope() {
    assert_eq!(opencode_scope(false), McpScope::Project);
    assert_eq!(opencode_scope(true), McpScope::User);
}

/// UT for the compatibility field declaration.
///
/// # Brief
/// - Build the declaration contributed by the MCP plugin.
/// - Verify the shared owner, user-only scope, and absence of injected defaults.
#[test]
fn ut_compatibility_fields_are_user_only_without_defaults() {
    let registration = compatibility_field_registration();
    assert_eq!(registration.owner, "compatibility_assets");
    let fields = registration
        .fields
        .iter()
        .map(|field| {
            (
                field.path.as_str(),
                field.writable.as_deref(),
                field.default.as_ref(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        fields,
        [
            ("opencodeCompat", Some(&[WritableSource::User][..]), None),
            ("claudeCompat", Some(&[WritableSource::User][..]), None),
            ("agentsCompat", Some(&[WritableSource::User][..]), None),
        ]
    );
}

/// Strict mode never opens project files, and a present managed file takes priority even if empty.
#[tokio::test]
async fn ut_managed_presence_precedes_strict_and_strict_skips_other_sources() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join(".mcp.json"), "intentionally invalid").unwrap();
    let mut store = LocalConfigStore::new(root.path(), None);
    store.strict = true;
    store.startup_dynamic = Some(Ok(BTreeMap::from([(
        "startup".to_owned(),
        stdio("startup"),
    )])));
    store.add_dynamic("runtime", stdio("runtime"));
    store.add_dynamic("plugin:managed:helper", stdio("plugin"));
    let loaded = store.load().await.unwrap();
    assert_eq!(loaded.sources.len(), 1);
    assert_eq!(source(&loaded, McpScope::Dynamic).servers.len(), 2);
    store.remove_dynamic("startup");
    let loaded = store.load().await.unwrap();
    assert!(
        !source(&loaded, McpScope::Dynamic)
            .servers
            .contains_key("startup")
    );

    let managed = root.path().join("managed-mcp.json");
    std::fs::write(&managed, r#"{"mcpServers": {}}"#).unwrap();
    store.managed_mcp_file = Some(managed);
    store.startup_dynamic = Some(Err("malformed dynamic".to_owned()));
    let loaded = store.load().await.unwrap();
    assert_eq!(loaded.sources.len(), 1);
    assert!(source(&loaded, McpScope::Enterprise).servers.is_empty());
}

/// The Additional file loads with its own path and loses a name collision to Project.
#[tokio::test]
async fn ut_additional_mcp_file_has_its_own_path_and_scope() {
    let root = tempfile::tempdir().unwrap();
    let additional = root.path().join("extra");
    std::fs::create_dir(&additional).unwrap();
    let file = additional.join(".mcp.json");
    std::fs::write(
        &file,
        serde_json::json!({ "mcpServers": {
            "additional": stdio("additional"), "both": stdio("additional")
        }})
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        root.path().join(".mcp.json"),
        serde_json::json!({ "mcpServers": {
            "both": stdio("project")
        }})
        .to_string(),
    )
    .unwrap();
    let mut store = LocalConfigStore::new(root.path(), None);
    store.additional_mcp_file = Some(file.clone());
    let loaded = store.load().await.unwrap();
    assert_eq!(
        source(&loaded, McpScope::Additional).config_path,
        Some(display_path(&file))
    );
    let merged = crate::config::merge(&loaded.sources);
    assert_eq!(merged.servers["additional"].scope, McpScope::Additional);
    assert_eq!(merged.servers["both"].scope, McpScope::Project);
}

/// Concurrent project writers must read, modify, and replace under the same lock.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ut_concurrent_project_edits_preserve_both_servers() {
    let root = tempfile::tempdir().unwrap();
    let store = LocalConfigStore::new(root.path(), None);
    let one = stdio("one");
    let two = stdio("two");
    let (first, second) = tokio::join!(
        store.set_server(WritableScope::Project, "one", Some(&one)),
        store.set_server(WritableScope::Project, "two", Some(&two)),
    );
    first.unwrap();
    second.unwrap();
    let loaded = store.load().await.unwrap();
    assert_eq!(source(&loaded, McpScope::Project).servers.len(), 2);
}

/// Plugin registrations keep their wire dynamic scope but never override a manual same-name entry.
#[tokio::test]
async fn ut_plugin_registrations_have_the_lowest_native_precedence() {
    let root = tempfile::tempdir().unwrap();
    let name = "plugin:example:server";
    std::fs::write(
        root.path().join(".mcp.json"),
        serde_json::json!({"mcpServers": {
            (name): stdio("project")
        }})
        .to_string(),
    )
    .unwrap();
    let store = LocalConfigStore::new(root.path(), None);
    store.add_dynamic(name, stdio("plugin"));
    let loaded = store.load().await.unwrap();
    assert_eq!(loaded.sources.first().unwrap().scope, McpScope::Dynamic);
    assert!(loaded.sources.first().unwrap().servers.contains_key(name));
    assert_eq!(
        crate::config::merge(&loaded.sources).servers[name].scope,
        McpScope::Project
    );
}

/// Rewriting an unchanged value must not race a Windows reader during rename.
#[tokio::test]
async fn ut_unchanged_project_value_does_not_replace_the_file() {
    let root = tempfile::tempdir().unwrap();
    let store = LocalConfigStore::new(root.path(), None);
    store
        .set_server(WritableScope::Project, "same", Some(&stdio("tool")))
        .await
        .unwrap();
    let path = root.path().join(".mcp.json");
    let modified = |path: &Path| std::fs::metadata(path).unwrap().modified().unwrap();
    let before = modified(&path);
    std::thread::sleep(std::time::Duration::from_millis(30));
    store
        .set_server(WritableScope::Project, "same", Some(&stdio("tool")))
        .await
        .unwrap();
    assert_eq!(modified(&path), before);
}
