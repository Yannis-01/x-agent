//! 生命周期：插件挂载后发布 MCP 服务，退役后撤回。

mod support;

use codeagent_plugin_mcp::{McpConfig, McpPlugin};
use codeagent_plugin_observability_service::{OperationRecordLimits, OperationRecordsHost};
use codeagent_plugin_tool_runtime::{
    ToolRuntimeHost, ToolRuntimeLimits, ToolRuntimeProviderPlugin,
};
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{PreparedPlugin, Runtime, ServiceVisibility};
use mcp_contracts::{McpServerState, McpService};
use std::num::NonZeroUsize;
use std::sync::Arc;
use tempfile::TempDir;
use tokio::runtime::Handle;

async fn mount_tools(runtime: &Runtime) {
    let authority = Arc::new(tool_execution_contracts::ToolAuthority::new());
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
    runtime
        .context()
        .spawn(PreparedPlugin::prepare(ToolRuntimeProviderPlugin, Arc::new(host)).unwrap())
        .await
        .unwrap();
}

#[tokio::test]
async fn the_service_is_published_while_mounted_and_withdrawn_on_dispose() {
    let directory = TempDir::new().unwrap();
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    mount_tools(&runtime).await;

    let published = || {
        context
            .reflect()
            .get::<McpService>(ServiceVisibility::Published)
            .unwrap()
    };
    assert!(published().is_none());

    let config = McpConfig::new(
        directory.path(),
        Arc::new(support::stdio_server::TestLauncher),
    );
    let fiber = context
        .spawn(PreparedPlugin::prepare(McpPlugin, config.clone()).unwrap())
        .await
        .unwrap();
    let service = published().expect("the MCP service is published");
    assert!(service.servers().await.unwrap().is_empty());

    // 在两次挂载之间出现的配置，重新挂载后立即可见。
    std::fs::write(
        directory.path().join(".mcp.json"),
        r#"{"mcpServers": {"broken": {"type": "stdio"}}}"#,
    )
    .unwrap();
    fiber.dispose().await.unwrap();
    assert!(published().is_none());

    let reloaded = context
        .spawn(PreparedPlugin::prepare(McpPlugin, config).unwrap())
        .await
        .unwrap();
    let servers = published().unwrap().servers().await.unwrap();
    assert_eq!(servers.len(), 1);
    assert_eq!(servers[0].name, "broken");
    assert_eq!(servers[0].state, McpServerState::Failed);
    assert!(
        servers[0]
            .error
            .as_deref()
            .is_some_and(|error| error.starts_with("invalid configuration"))
    );
    reloaded.dispose().await.unwrap();
}

#[tokio::test]
async fn the_plugin_stays_pending_until_the_tool_runtime_is_published() {
    let directory = TempDir::new().unwrap();
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();

    // 工具运行时是硬依赖：它尚未发布时，插件不会发布自己的服务。
    let fiber = context
        .spawn(
            PreparedPlugin::prepare(
                McpPlugin,
                McpConfig::new(
                    directory.path(),
                    Arc::new(support::stdio_server::TestLauncher),
                ),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    assert!(
        context
            .reflect()
            .get::<McpService>(ServiceVisibility::Published)
            .unwrap()
            .is_none()
    );

    mount_tools(&runtime).await;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while context
        .reflect()
        .get::<McpService>(ServiceVisibility::Published)
        .unwrap()
        .is_none()
    {
        assert!(
            std::time::Instant::now() < deadline,
            "the MCP service was not published"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn environment_denylist_survives_plugin_restart() {
    const LISTS: [&str; 2] = ["other, denied", r#"["other","denied"]"#];
    let configured = std::env::var("CODEAGENT3_LOCKED_MCP_SERVERS").unwrap_or_default();
    if !LISTS.contains(&configured.as_str()) {
        for list in LISTS {
            assert!(
                std::process::Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", "environment_denylist_survives_plugin_restart"])
                    .env("CODEAGENT3_LOCKED_MCP_SERVERS", list)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        return;
    }
    codeagent_plugin_environment_management::ensure_test_environment();
    let directory = TempDir::new().unwrap();
    std::fs::write(
        directory.path().join(".mcp.json"),
        r#"{"mcpServers":{"denied":{"type":"stdio","command":"example"}}}"#,
    )
    .unwrap();
    let runtime = Runtime::new(Handle::current());
    mount_tools(&runtime).await;
    let context = runtime.context();
    let config = McpConfig::new(
        directory.path(),
        Arc::new(support::stdio_server::TestLauncher),
    );

    let fiber = context
        .spawn(PreparedPlugin::prepare(McpPlugin, config).unwrap())
        .await
        .unwrap();
    let check = || async {
        let servers = context
            .get::<McpService>()
            .unwrap()
            .call_async(|service, _| async move { service.servers().await })
            .await
            .unwrap()
            .unwrap();
        let denied = servers.iter().find(|s| s.name == "denied").unwrap();
        assert_eq!(denied.state, McpServerState::Disabled);
        assert_eq!(denied.error.as_deref(), Some("disabled at launch"));
    };
    check().await;
    fiber.restart().await.unwrap();
    check().await;
    fiber.dispose().await.unwrap();
}
