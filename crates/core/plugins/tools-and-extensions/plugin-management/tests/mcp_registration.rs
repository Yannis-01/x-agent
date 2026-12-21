//! 已启用的插件把它携带的 MCP 服务器登记到 MCP 客户端，被禁用、卸载或者插件
//! 管理退役时移除它们。
//!
//! 这里用一个记录调用的 MCP 客户端替身代替真实的 MCP 插件，不启动任何服务器。
//! 通过真实的配置插件验证启用和禁用。

use codeagent_plugin_configuration_and_feature_flags::{SettingsPlugin, settings::SettingsPaths};
use codeagent_plugin_plugin_management::{
    ComponentCatalogs, PluginCatalog, PluginConfig, PluginManagementPlugin, SharedPluginCatalog,
};
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{
    InjectSpec, Plugin, PluginRunContext, PreparedPlugin, Runtime, ServiceVisibility,
};
use mcp_contracts::{
    ElicitationAction, McpAddOutcome, McpAddRequest, McpAddSource, McpBackend, McpCapabilities,
    McpError, McpFuture, McpRemovedServer, McpScope, McpServerState, McpServerStatus,
    McpServerSummary, McpService, McpToolInfo, McpToolResult, McpTransport, McpTransportConfig,
};
use plugin_management_contracts::{
    AddMarketplaceRequest, InstallRequest, PluginManagementService, PluginScope, RemoveRequest,
    SetEnabledRequest,
};
use std::collections::BTreeMap;
use std::convert::Infallible;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const INLINE_SERVER: &str = "plugin:toolkit:inline";
const NOTES_SERVER: &str = "plugin:toolkit:notes";

/// 记录调用的 MCP 客户端替身。
#[derive(Default)]
struct RecordingMcp {
    calls: Mutex<Vec<String>>,
    servers: Mutex<BTreeMap<String, McpTransportConfig>>,
}

impl RecordingMcp {
    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    fn transport(&self, name: &str) -> Option<McpTransportConfig> {
        self.servers.lock().unwrap().get(name).cloned()
    }
}

impl McpBackend for RecordingMcp {
    fn connected_servers(&self) -> Vec<McpServerSummary> {
        self.servers
            .lock()
            .unwrap()
            .keys()
            .map(|name| McpServerSummary {
                name: name.clone(),
                tool_count: 1,
            })
            .collect()
    }

    fn servers(&self) -> McpFuture<'_, Vec<McpServerStatus>> {
        Box::pin(async move { Ok(Vec::new()) })
    }

    fn add(&self, request: McpAddRequest) -> McpFuture<'_, McpAddOutcome> {
        Box::pin(async move {
            let name = request.name.clone();
            self.calls
                .lock()
                .unwrap()
                .push(format!("add {name} persist={}", request.persist));
            let transport = match request.source {
                McpAddSource::Config { transport, .. } => transport,
                McpAddSource::Market { .. } => {
                    return Err(McpError::Unsupported(
                        "the market is not available".to_owned(),
                    ));
                }
            };
            self.servers.lock().unwrap().insert(name.clone(), transport);
            Ok(McpAddOutcome {
                status: McpServerStatus {
                    name,
                    state: McpServerState::Connected,
                    error: None,
                    scope: McpScope::Dynamic,
                    origin: None,
                    transport: Some(McpTransport::Stdio),
                    config_path: None,
                    tools: Vec::new(),
                    authenticated: None,
                    capabilities: McpCapabilities::default(),
                },
                existed: false,
            })
        })
    }

    fn remove(&self, name: &str, scope: Option<McpScope>) -> McpFuture<'_, McpRemovedServer> {
        let name = name.to_owned();
        Box::pin(async move {
            self.calls.lock().unwrap().push(format!(
                "remove {name} scope={}",
                scope.map_or("none", McpScope::as_str)
            ));
            self.servers
                .lock()
                .unwrap()
                .remove(&name)
                .map(|_| McpRemovedServer {
                    name: name.to_owned(),
                    scope: McpScope::Dynamic,
                    config_path: None,
                })
                .ok_or_else(|| McpError::NotFound(name.to_owned()))
        })
    }

    fn connect(&self, name: &str) -> McpFuture<'_, McpServerStatus> {
        let name = name.to_owned();
        Box::pin(async move { Err(McpError::NotFound(name)) })
    }

    fn disconnect(&self, name: &str) -> McpFuture<'_, McpServerStatus> {
        let name = name.to_owned();
        Box::pin(async move { Err(McpError::NotFound(name)) })
    }

    fn disconnect_all(&self) -> McpFuture<'_, usize> {
        Box::pin(async move { Ok(0) })
    }

    fn tools(&self) -> McpFuture<'_, Vec<McpToolInfo>> {
        Box::pin(async move { Ok(Vec::new()) })
    }

    fn call_tool(
        &self,
        server: &str,
        tool: &str,
        arguments: serde_json::Value,
    ) -> McpFuture<'_, McpToolResult> {
        let _ = (server, tool, arguments);
        Box::pin(async move {
            Err(McpError::Unsupported(
                "tools cannot be called here".to_owned(),
            ))
        })
    }

    fn elicitations(&self) -> McpFuture<'_, Vec<mcp_contracts::McpElicitation>> {
        Box::pin(async move { Ok(Vec::new()) })
    }

    fn reply_elicitation(
        &self,
        server: &str,
        elicitation_id: Option<&str>,
        action: ElicitationAction,
        content: Option<serde_json::Value>,
    ) -> McpFuture<'_, ()> {
        let _ = (server, elicitation_id, action, content);
        Box::pin(async move { Err(McpError::Unsupported("no elicitation".to_owned())) })
    }
}

/// 把替身作为 `codeagent.mcp` 发布的测试插件。
struct ProvideMcp;

impl Plugin for ProvideMcp {
    type Config = Arc<RecordingMcp>;
    type Input = Arc<RecordingMcp>;
    type PrepareError = Infallible;
    type ApplyError = std::io::Error;

    fn name(&self) -> &str {
        "test.recording-mcp"
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        mcp: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        context
            .provide(Arc::new(McpService::from_arc(mcp.clone())))
            .map(|_| ())
            .map_err(std::io::Error::other)
    }
}

/// 一个正在运行的环境：配置插件、MCP 替身和插件管理都已挂载。
struct Mounted {
    _directory: tempfile::TempDir,
    project: PathBuf,
    mcp: Arc<RecordingMcp>,
    plugin_management: cordis_plugin_sdk::FiberHandle,
    service: Arc<PluginManagementService>,
}

fn write(root: &Path, relative: &str, content: &str) {
    let path = root.join(relative);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

/// 一个名为 `team` 的本地市场，其中的 `toolkit` 携带两台 MCP 服务器：一台写在
/// 清单里，一台写在插件根目录的 `.mcp.json` 里。
fn marketplace(root: &Path) -> PathBuf {
    let team = root.join("team");
    write(
        &team,
        ".cac-plugin/marketplace.json",
        r#"{"name":"team","owner":{"name":"Platform"},"plugins":[
            {"name":"toolkit"},
            {"name":"broken","version":"0.1.0"}
        ]}"#,
    );
    write(
        &team,
        "plugins/toolkit/.cac-plugin/plugin.json",
        r#"{"name":"toolkit","mcpServers":{"inline":{"type":"stdio","command":"${CODEAGENT3_PLUGIN_ROOT}/run.sh"}}}"#,
    );
    write(
        &team,
        "plugins/toolkit/.mcp.json",
        r#"{"notes":{"command":"notes-server","args":["${CODEAGENT3_PLUGIN_DATA}"]}}"#,
    );
    write(
        &team,
        "plugins/broken/.cac-plugin/plugin.json",
        r#"{"name":"broken","mcpServers":{"good":{"command":"good-server"},"bad":{"type":"stdio"}}}"#,
    );
    team
}

async fn mounted() -> Mounted {
    let directory = tempfile::TempDir::new().unwrap();
    let project = directory.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let team = marketplace(directory.path());
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let settings = PreparedPlugin::prepare(
        SettingsPlugin,
        Some(SettingsPaths {
            user_dir: directory.path().join("user").join(".cac"),
            additional_dir: None,
            home_dir: directory.path().join("user"),
        }),
    )
    .expect("the settings plugin must prepare");
    context.spawn(settings).await.unwrap();
    let mcp = Arc::new(RecordingMcp::default());
    context
        .spawn(PreparedPlugin::prepare(ProvideMcp, mcp.clone()).unwrap())
        .await
        .unwrap();
    let config = PluginConfig::new(directory.path().join("root"), &project);
    let plugin_management = context
        .spawn(PreparedPlugin::prepare(PluginManagementPlugin, config).unwrap())
        .await
        .unwrap();
    let service = context
        .reflect()
        .get::<PluginManagementService>(ServiceVisibility::Published)
        .unwrap()
        .expect("the plugin management service is published");
    service
        .add_marketplace(&AddMarketplaceRequest {
            source: team.to_string_lossy().into_owned(),
            directory: None,
        })
        .await
        .unwrap();
    mcp.calls.lock().unwrap().clear();
    Mounted {
        _directory: directory,
        project,
        mcp,
        plugin_management,
        service,
    }
}

async fn install(mounted: &Mounted, plugin_id: &str) {
    mounted
        .service
        .install(&InstallRequest {
            plugin_id: plugin_id.to_owned(),
            marketplace: None,
            version: None,
            scope: PluginScope::User,
            directory: Some(mounted.project.clone()),
        })
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_enabled_plugin_registers_its_servers_with_the_plugin_prefix() {
    let mounted = mounted().await;

    install(&mounted, "toolkit").await;

    let calls = mounted.mcp.calls();
    assert_eq!(
        calls,
        [
            format!("add {INLINE_SERVER} persist=false"),
            format!("add {NOTES_SERVER} persist=false"),
        ]
    );
    // 清单里声明的服务器可以用插件目录的变量。
    let McpTransportConfig::Stdio { command, env, .. } =
        mounted.mcp.transport(INLINE_SERVER).unwrap()
    else {
        panic!("the inline server starts a local process");
    };
    assert!(command.ends_with("run.sh"), "{command}");
    assert!(command.contains("cache"), "{command}");
    assert!(
        command.contains("team") && command.contains("toolkit"),
        "{command}"
    );
    assert!(
        env.contains_key("CODEAGENT3_PLUGIN_DATA"),
        "the process learns the data directory: {env:?}"
    );
    // 没有写 `type` 的服务器按本地进程处理，变量指向插件的数据目录。
    let McpTransportConfig::Stdio { command, args, .. } =
        mounted.mcp.transport(NOTES_SERVER).unwrap()
    else {
        panic!("the notes server starts a local process");
    };
    assert_eq!(command, "notes-server");
    assert_eq!(args.len(), 1);
    assert!(args[0].contains("data"), "{}", args[0]);

    // 插件详情列出登记后的名称。
    let detail = mounted.service.detail("toolkit", None, None).await.unwrap();
    assert_eq!(detail.components.mcp_servers, [INLINE_SERVER, NOTES_SERVER]);
    assert!(
        detail.installed.errors.is_empty(),
        "{:?}",
        detail.installed.errors
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn disabling_a_plugin_removes_its_servers_and_enabling_brings_them_back() {
    let mounted = mounted().await;
    install(&mounted, "toolkit").await;
    mounted.mcp.calls.lock().unwrap().clear();

    mounted
        .service
        .set_enabled(&SetEnabledRequest {
            plugin_id: "toolkit".to_owned(),
            enabled: false,
            directory: Some(mounted.project.clone()),
        })
        .await
        .unwrap();

    assert_eq!(
        mounted.mcp.calls(),
        [
            format!("remove {INLINE_SERVER} scope=dynamic"),
            format!("remove {NOTES_SERVER} scope=dynamic"),
        ]
    );

    mounted
        .service
        .set_enabled(&SetEnabledRequest {
            plugin_id: "toolkit".to_owned(),
            enabled: true,
            directory: Some(mounted.project.clone()),
        })
        .await
        .unwrap();
    let calls = mounted.mcp.calls();
    assert_eq!(calls.len(), 4, "{calls:?}");
    assert_eq!(
        &calls[2..],
        &[
            format!("add {INLINE_SERVER} persist=false"),
            format!("add {NOTES_SERVER} persist=false"),
        ][..]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn uninstalling_a_plugin_removes_its_servers() {
    let mounted = mounted().await;
    install(&mounted, "toolkit").await;
    mounted.mcp.calls.lock().unwrap().clear();

    mounted
        .service
        .remove(&RemoveRequest {
            plugin_id: "toolkit".to_owned(),
            scope: None,
            keep_data: false,
            directory: None,
        })
        .await
        .unwrap();

    assert_eq!(
        mounted.mcp.calls(),
        [
            format!("remove {INLINE_SERVER} scope=dynamic"),
            format!("remove {NOTES_SERVER} scope=dynamic"),
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_plugin_with_an_invalid_server_reports_it_and_registers_the_others() {
    let mounted = mounted().await;

    install(&mounted, "broken").await;

    assert_eq!(
        mounted.mcp.calls(),
        ["add plugin:broken:good persist=false"]
    );
    let detail = mounted.service.detail("broken", None, None).await.unwrap();
    assert_eq!(detail.components.mcp_servers, ["plugin:broken:good"]);
    assert_eq!(
        detail.installed.errors.len(),
        1,
        "{:?}",
        detail.installed.errors
    );
    assert!(
        detail.installed.errors[0].contains("MCP server \"bad\""),
        "{:?}",
        detail.installed.errors
    );
    // 配置有问题的插件被报告为加载失败，原因写在错误信息里；它的其余组件照常
    // 提供。
    assert!(detail.installed.enabled);
    assert_eq!(
        detail.installed.status,
        plugin_management_contracts::PluginStatus::Failed
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retiring_plugin_management_removes_every_plugin_server() {
    let mounted = mounted().await;
    install(&mounted, "toolkit").await;
    install(&mounted, "broken").await;
    mounted.mcp.calls.lock().unwrap().clear();

    mounted.plugin_management.dispose().await.unwrap();

    let calls = mounted.mcp.calls();
    // 移除的顺序与登记时一致，按名称排序。
    assert_eq!(
        calls,
        [
            "remove plugin:broken:good scope=dynamic".to_owned(),
            format!("remove {INLINE_SERVER} scope=dynamic"),
            format!("remove {NOTES_SERVER} scope=dynamic"),
        ]
    );
}

/// 不经过 Cordis，直接使用插件目录：MCP 客户端没有挂载时，插件照常工作。
#[tokio::test]
async fn without_an_mcp_client_plugins_still_work() {
    let directory = tempfile::TempDir::new().unwrap();
    let project = directory.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let team = marketplace(directory.path());
    let catalog = Arc::new(PluginCatalog::new(
        PluginConfig::new(directory.path().join("root"), &project),
        None,
        ComponentCatalogs::default(),
    ));
    let service = PluginManagementService::new(SharedPluginCatalog(catalog.clone()));
    service
        .add_marketplace(&AddMarketplaceRequest {
            source: team.to_string_lossy().into_owned(),
            directory: None,
        })
        .await
        .unwrap();

    service
        .install(&InstallRequest {
            plugin_id: "toolkit".to_owned(),
            marketplace: None,
            version: None,
            scope: PluginScope::User,
            directory: Some(project.clone()),
        })
        .await
        .unwrap();

    let detail = service.detail("toolkit", None, None).await.unwrap();
    // 服务器没有登记到任何地方，但声明仍然被检查并列出。
    assert_eq!(detail.components.mcp_servers, [INLINE_SERVER, NOTES_SERVER]);
    catalog.retire().await;
}

#[tokio::test]
async fn inline_directory_from_env_is_reloaded_when_the_plugin_restarts() {
    const DIRS: &str = r#"["team/plugins/toolkit"]"#;
    if std::env::var("CODEAGENT3_PLUGIN_DIRS").as_deref() != Ok(DIRS) {
        assert!(
            std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "inline_directory_from_env_is_reloaded_when_the_plugin_restarts"
                ])
                .env("CODEAGENT3_PLUGIN_DIRS", DIRS)
                .status()
                .unwrap()
                .success()
        );
        return;
    }
    codeagent_plugin_environment_management::ensure_test_environment();
    let dir = tempfile::tempdir().unwrap();
    marketplace(dir.path());
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let mcp = Arc::new(RecordingMcp::default());
    context
        .spawn(PreparedPlugin::prepare(ProvideMcp, mcp.clone()).unwrap())
        .await
        .unwrap();
    let config = PluginConfig::new(dir.path().join("root"), dir.path());
    let fiber = context
        .spawn(PreparedPlugin::prepare(PluginManagementPlugin, config).unwrap())
        .await
        .unwrap();
    assert!(mcp.transport(INLINE_SERVER).is_some());
    mcp.calls.lock().unwrap().clear();
    fiber.restart().await.unwrap();
    assert!(
        mcp.calls()
            .contains(&format!("add {INLINE_SERVER} persist=false"))
    );
    assert!(mcp.transport(INLINE_SERVER).is_some());
    fiber.dispose().await.unwrap();
    assert!(mcp.transport(INLINE_SERVER).is_none());
}
