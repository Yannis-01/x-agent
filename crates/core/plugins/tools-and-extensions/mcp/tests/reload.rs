//! `server.reload` 在 MCP 插件上的行为：重新读取配置，让作用域内的连接与
//! 当前的配置和策略一致，并把结果报告给发起方。
//!
//! 服务器是测试程序自身的一个副本（见 `support::stdio_server`）。测试挂载工具
//! 运行时和 MCP 插件，再像 Bootstrap 一样派发 `server.reload.requested`。

mod support;

use codeagent_plugin_mcp::{McpConfig, McpPlugin};
use codeagent_plugin_observability_service::{OperationRecordLimits, OperationRecordsHost};
use codeagent_plugin_tool_runtime::{
    ToolRuntimeHost, ToolRuntimeLimits, ToolRuntimeProviderPlugin,
};
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{DispatchMode, EventRouting, PreparedPlugin, Runtime, ServiceVisibility};
use core_contracts::{AgentId, SessionId};
use core_runtime_services::server_lifecycle::{
    ReloadPartResult, ReloadRequested, ReloadScope, ReloadType,
};
use mcp_contracts::{McpServerState, McpServerStatus, McpService};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use support::stdio_server;
use tempfile::TempDir;
use tokio::runtime::Handle;
use tool_execution_contracts::{
    ToolAccessPolicy, ToolAuthority, ToolCatalog, ToolRuntimeService, ToolSchemaQuery,
};

/// 一次测试的装配结果。
struct Harness {
    runtime: Runtime,
    _directory: TempDir,
    /// 项目级配置文件的位置。
    project_file: PathBuf,
    /// 测试用的主目录，全局状态文件在它的 `user/.cac.json`。保留它，临时目录才会在
    /// 测试期间一直存在。
    _home: support::settings::Home,
    /// 运行时的上下文，用来取得配置插件发布的写入服务。
    context: cordis_plugin_sdk::Context,
    authority: Arc<ToolAuthority>,
    tools: Arc<ToolRuntimeService>,
    mcp: Arc<McpService>,
    fiber: cordis_plugin_sdk::FiberHandle,
}

/// 工具运行时当前对根作用域可见的工具名。
fn visible_tools(harness: &Harness) -> Vec<String> {
    let caller = harness
        .authority
        .caller(
            AgentId::new("tester"),
            SessionId::new("session"),
            Vec::new(),
        )
        .unwrap();
    let access = ToolAccessPolicy::new(
        caller,
        harness.authority.root_scope(),
        None,
        BTreeSet::new(),
    )
    .unwrap();
    let snapshot = harness
        .tools
        .schemas(&ToolSchemaQuery::new(access))
        .unwrap();
    snapshot
        .infos()
        .iter()
        .map(|info| info.schema.name.as_str().to_owned())
        .collect()
}

/// 写好项目配置并挂载工具运行时和 MCP 插件。
async fn mount(servers: Value) -> Harness {
    let directory = tempfile::tempdir().unwrap();
    let project_file = directory.path().join(".mcp.json");
    std::fs::write(
        &project_file,
        serde_json::to_string(&json!({ "mcpServers": servers })).unwrap(),
    )
    .unwrap();

    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    // 用户级的服务器由配置插件保存在全局状态文件里。
    let home = support::settings::Home::new();
    home.mount(&context).await;
    let authority = Arc::new(ToolAuthority::new());
    let limit = |value| NonZeroUsize::new(value).expect("nonzero limit");
    let limits = OperationRecordLimits {
        max_operations: limit(256),
        max_active: limit(128),
        max_marks: limit(32),
        max_query: limit(256),
        max_storage_bytes: limit(4 * 1024 * 1024),
    };
    let recorder = OperationRecordsHost::new(limits).unwrap().recorder();
    let host = ToolRuntimeHost::new(
        Arc::clone(&authority),
        ToolRuntimeLimits::default(),
        Handle::current(),
        recorder,
    )
    .unwrap();
    context
        .spawn(PreparedPlugin::prepare(ToolRuntimeProviderPlugin, Arc::new(host)).unwrap())
        .await
        .unwrap();
    let tools = context
        .reflect()
        .get::<ToolRuntimeService>(ServiceVisibility::Published)
        .unwrap()
        .expect("the tool runtime is published");

    let config = McpConfig::new(
        directory.path(),
        Arc::new(support::stdio_server::TestLauncher),
    )
    .with_global_store(&home.global_store)
    .with_tool_scope(authority.root_scope());
    let fiber = context
        .spawn(PreparedPlugin::prepare(McpPlugin, config).unwrap())
        .await
        .unwrap();
    let mcp = context
        .reflect()
        .get::<McpService>(ServiceVisibility::Published)
        .unwrap()
        .expect("the MCP service is published");

    Harness {
        runtime,
        _directory: directory,
        project_file,
        _home: home,
        context,
        authority,
        tools,
        mcp,
        fiber,
    }
}

/// 改写项目级配置。
fn write_project(harness: &Harness, servers: Value) {
    std::fs::write(
        &harness.project_file,
        serde_json::to_string(&json!({ "mcpServers": servers })).unwrap(),
    )
    .unwrap();
}

/// 像运行中的其他写入方一样，经配置插件在全局状态文件里新增或覆盖用户级的服务器。
async fn write_state(harness: &Harness, servers: Value) {
    support::settings::set_user_servers(&harness.context, servers).await;
}

/// 像 Bootstrap 一样派发一次重载，返回订阅者的结果。
async fn reload(
    harness: &Harness,
    target: ReloadType,
    scope: ReloadScope,
) -> Vec<ReloadPartResult> {
    harness
        .runtime
        .context()
        .with_event_routing(EventRouting::Broadcast)
        .events()
        .dispatch::<ReloadRequested>(
            DispatchMode::Parallel,
            ReloadRequested {
                reload_id: "reload-test".to_owned(),
                scope,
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

/// 一台服务器当前的状态；它不在配置里时为空。
async fn status_of(harness: &Harness, name: &str) -> Option<McpServerStatus> {
    harness
        .mcp
        .servers()
        .await
        .unwrap()
        .into_iter()
        .find(|status| status.name == name)
}

/// 等到 `name` 的状态变成 `state`。连接在后台建立，结果通过登记任务回传。
async fn wait_state(harness: &Harness, name: &str, state: McpServerState) -> McpServerStatus {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let statuses = harness.mcp.servers().await.unwrap();
        if let Some(status) = statuses
            .iter()
            .find(|status| status.name == name && status.state == state)
        {
            return status.clone();
        }
        assert!(
            Instant::now() < deadline,
            "{name} did not reach {state:?}: {statuses:?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn mcp_tools(harness: &Harness) -> Vec<String> {
    let mut names: Vec<String> = visible_tools(harness)
        .into_iter()
        .filter(|name| name.starts_with("mcp__"))
        .collect();
    names.sort();
    names
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reload_connects_a_server_added_after_startup() {
    let harness = mount(json!({})).await;
    assert!(harness.mcp.servers().await.unwrap().is_empty());

    // 配置文件在启动之后才有第一台服务器。
    write_project(&harness, json!({ "test": stdio_server::server_config() }));
    let results = reload(&harness, ReloadType::Mcp, ReloadScope::All).await;
    assert_eq!(results.len(), 1, "exactly one participant answers mcp");
    assert_eq!(results[0].success, 1, "{results:?}");
    assert_eq!(results[0].failed, 0, "{results:?}");
    assert!(results[0].errors.is_empty(), "{results:?}");

    let status = wait_state(&harness, "test", McpServerState::Connected).await;
    assert_eq!(status.tools.len(), 3);
    let tools = harness.mcp.tools().await.unwrap();
    assert_eq!(tools.len(), 3);
    assert_eq!(
        mcp_tools(&harness),
        [
            "mcp__test__broken_schema",
            "mcp__test__echo",
            "mcp__test__fail"
        ]
    );
    harness.fiber.dispose().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reload_keeps_an_unchanged_server_and_reports_one_that_cannot_connect() {
    let mut servers = json!({ "test": stdio_server::server_config() });
    let harness = mount(servers.clone()).await;
    wait_state(&harness, "test", McpServerState::Connected).await;

    // 一台保持不变，另一台的程序不存在，无法启动。
    servers["missing"] = json!({
        "type": "stdio",
        "command": "a-server-that-does-not-exist"
    });
    write_project(&harness, servers);
    let results = reload(&harness, ReloadType::Mcp, ReloadScope::All).await;
    assert_eq!(results.len(), 1);
    // 配置没有变化的那台保持连接，计为刷新成功。
    assert_eq!(results[0].success, 1, "{results:?}");
    assert_eq!(results[0].failed, 1, "{results:?}");
    assert_eq!(results[0].errors.len(), 1, "{results:?}");
    assert!(results[0].errors[0].starts_with("missing:"), "{results:?}");

    let kept = wait_state(&harness, "test", McpServerState::Connected).await;
    assert_eq!(kept.tools.len(), 3);
    wait_state(&harness, "missing", McpServerState::Failed).await;
    harness.fiber.dispose().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reload_disconnects_a_server_removed_from_the_config() {
    let harness = mount(json!({ "test": stdio_server::server_config() })).await;
    wait_state(&harness, "test", McpServerState::Connected).await;
    assert_eq!(mcp_tools(&harness).len(), 3);

    write_project(&harness, json!({}));
    let results = reload(&harness, ReloadType::Mcp, ReloadScope::All).await;
    assert_eq!(results.len(), 1);
    // 移除的服务器既不算刷新成功，也不算失败。
    assert_eq!(results[0].success, 0, "{results:?}");
    assert_eq!(results[0].failed, 0, "{results:?}");
    assert!(results[0].errors.is_empty(), "{results:?}");

    assert!(harness.mcp.servers().await.unwrap().is_empty());
    assert!(harness.mcp.tools().await.unwrap().is_empty());
    assert!(mcp_tools(&harness).is_empty());
    harness.fiber.dispose().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reload_honours_the_scope_and_reports_invalid_configuration() {
    let harness = mount(json!({})).await;
    // 先等登记任务完成启动：它启动时读取的配置还是空的。
    assert!(harness.mcp.servers().await.unwrap().is_empty());
    write_project(
        &harness,
        json!({
            "test": stdio_server::server_config(),
            // 既没有 `type` 也没有 `command`，无法确定传输方式：这台服务器的配置不合法。
            "broken": { "url": "http://127.0.0.1:1/mcp" }
        }),
    );
    write_state(
        &harness,
        json!({ "user-server": stdio_server::server_config() }),
    )
    .await;

    // 只重载用户级：项目级的服务器不受影响，配置不合法的那台也不在报告里。
    let results = reload(&harness, ReloadType::Mcp, ReloadScope::User).await;
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].success, 1, "{results:?}");
    assert_eq!(results[0].failed, 0, "{results:?}");
    wait_state(&harness, "user-server", McpServerState::Connected).await;
    let project = status_of(&harness, "test").await.unwrap();
    assert_eq!(project.state, McpServerState::Disabled);

    // 重载全部作用域：项目级的服务器连上，配置不合法的那台计为失败。
    let results = reload(&harness, ReloadType::Mcp, ReloadScope::All).await;
    assert_eq!(results.len(), 1);
    // 用户级的那台配置没有变化，保持连接。
    assert_eq!(results[0].success, 2, "{results:?}");
    assert_eq!(results[0].failed, 1, "{results:?}");
    assert_eq!(results[0].errors.len(), 1, "{results:?}");
    assert!(
        results[0].errors[0].starts_with("broken: invalid configuration"),
        "{results:?}"
    );
    wait_state(&harness, "test", McpServerState::Connected).await;
    assert_eq!(mcp_tools(&harness).len(), 6);
    harness.fiber.dispose().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_listener_only_answers_the_mcp_type() {
    let harness = mount(json!({ "test": stdio_server::server_config() })).await;
    wait_state(&harness, "test", McpServerState::Connected).await;
    for target in [
        ReloadType::Skills,
        ReloadType::Commands,
        ReloadType::Agents,
        ReloadType::Extensions,
        ReloadType::Plugins,
    ] {
        assert!(
            reload(&harness, target, ReloadScope::All).await.is_empty(),
            "{target:?} is not answered by the MCP client"
        );
    }
    // 状态里 `McpServerState` 只是用来确认连接仍然在。
    let status = harness
        .mcp
        .servers()
        .await
        .unwrap()
        .into_iter()
        .find(|status| status.name == "test")
        .unwrap();
    assert_eq!(status.state, McpServerState::Connected);
    harness.fiber.dispose().await.unwrap();
}
