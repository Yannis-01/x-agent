//! MCP 工具列表变化时，本插件发布的公开事件经事件总线到达客户端。
//!
//! 连接成功（工具可用）和断开（工具被移除）各发布一次 `mcp.tools.changed`，属性里只有
//! `server`，与重构前的约定一致。

mod support;

use codeagent_plugin_mcp::{McpConfig, McpPlugin};
use codeagent_plugin_observability_service::{OperationRecordLimits, OperationRecordsHost};
use codeagent_plugin_plugin_framework::EventScopesPlugin;
use codeagent_plugin_sdk_integration::plugin::public_events::{
    PublicEventAdapterConfig, PublicEventAdaptersPlugin,
};
use codeagent_plugin_sdk_integration::sse_event_bus::{
    EventBusOptions, PublicEventCatalog, SseEventBusConfig, SseEventBusPlugin, SseEventBusService,
};
use codeagent_plugin_tool_runtime::{
    ToolRuntimeHost, ToolRuntimeLimits, ToolRuntimeProviderPlugin,
};
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{PreparedPlugin, Runtime, ServiceVisibility};
use core_contracts::sse_event::ServerEvent;
use core_runtime_services::event_scopes::EventScopesService;
use mcp_contracts::{McpServerState, McpService};
use serde_json::json;
use std::{num::NonZeroUsize, path::Path, sync::Arc, time::Duration};
use tempfile::TempDir;
use tokio::runtime::Handle;

/// 等到服务器连接完成；启动时的自动连接在测试订阅之前发生，不计入事件的次数。
async fn wait_until_connected(mcp: &McpService, name: &str) {
    let mut last = Vec::new();
    let connected = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            last = mcp.servers().await.unwrap();
            if last
                .iter()
                .any(|status| status.name == name && status.state == McpServerState::Connected)
            {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    if !matches!(connected, Ok(true)) {
        panic!("the test server did not connect; statuses: {last:?}");
    }
}

/// 收集事件总线上的 `mcp.tools.changed` 事件：静默一段时间后认为不再有新事件。
async fn tools_changed_events(
    events: &mut tokio::sync::broadcast::Receiver<ServerEvent>,
) -> Vec<ServerEvent> {
    let mut published = Vec::new();
    let idle = Duration::from_millis(1500);
    loop {
        match tokio::time::timeout(idle, events.recv()).await {
            Ok(Ok(event)) => {
                // 信封路径账本记领域名；对外 wire 名在读侧翻译（conversions 表）。
                if event.event_type == "mcp/tools.changed" {
                    published.push(event);
                }
            }
            Ok(Err(_)) | Err(_) => return published,
        }
    }
}

/// 装配事件总线和工具运行时，在 `directory` 下挂载 MCP 插件。`directory` 下的 `.mcp.json`
/// 由调用方准备。返回的运行时要保留到测试结束，丢弃时插件随之卸载。
async fn mount_mcp(directory: &Path) -> (Runtime, Arc<McpService>, SseEventBusService) {
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let scopes_plugin = context.plugin(EventScopesPlugin, ()).await.unwrap();
    scopes_plugin.ready().await.unwrap();
    let scopes = context
        .get::<EventScopesService>()
        .unwrap()
        .call(|service, _| service.clone())
        .unwrap();
    let bus_plugin = context
        .plugin(
            SseEventBusPlugin,
            SseEventBusConfig {
                catalog: PublicEventCatalog::default(),
                options: EventBusOptions::default(),
                scopes: Some(Arc::new(scopes.clone())),
                output: None,
            },
        )
        .await
        .unwrap();
    bus_plugin.ready().await.unwrap();
    let adapter = context
        .plugin(
            PublicEventAdaptersPlugin,
            PublicEventAdapterConfig::default(),
        )
        .await
        .unwrap();
    adapter.ready().await.unwrap();

    let authority = Arc::new(tool_execution_contracts::ToolAuthority::new());
    let limit = |value: usize| NonZeroUsize::new(value).expect("nonzero limit");
    let recorder = OperationRecordsHost::new(OperationRecordLimits {
        max_operations: limit(256),
        max_active: limit(128),
        max_marks: limit(32),
        max_query: limit(256),
        max_storage_bytes: limit(4 * 1024 * 1024),
    })
    .unwrap()
    .recorder();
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

    let mcp = context
        .plugin(
            McpPlugin,
            McpConfig::new(directory, Arc::new(support::stdio_server::TestLauncher))
                // 工具登记到上面这个工具运行时的作用域里。
                .with_tool_scope(authority.root_scope()),
        )
        .await
        .unwrap();
    mcp.ready().await.unwrap();
    let mcp = context
        .reflect()
        .get::<McpService>(ServiceVisibility::Published)
        .ok()
        .flatten()
        .expect("the MCP service is published");
    let bus = context
        .get::<SseEventBusService>()
        .unwrap()
        .call(|service, _| service.clone())
        .unwrap();
    (runtime, mcp, bus)
}

/// 在 `directory` 下写一份项目配置，只含一台名为 `name` 的测试服务器。
fn write_project_config(directory: &Path, name: &str) {
    std::fs::write(
        directory.join(".mcp.json"),
        json!({ "mcpServers": { name: support::stdio_server::server_config() } }).to_string(),
    )
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn connecting_and_disconnecting_publish_the_public_tools_changed_event() {
    let directory = TempDir::new().unwrap();
    write_project_config(directory.path(), "test");
    let (_runtime, mcp, bus) = mount_mcp(directory.path()).await;
    wait_until_connected(&mcp, "test").await;
    let mut events = bus.subscribe();

    // 显式连接：重新握手，工具重新登记，发布一次。
    mcp.connect("test").await.unwrap();
    wait_until_connected(&mcp, "test").await;
    // 断开：工具被注销，再发布一次。
    let disconnected = mcp.disconnect("test").await.unwrap();
    assert_eq!(disconnected.state, McpServerState::Disabled);

    let published = tools_changed_events(&mut events).await;
    assert_eq!(
        published.len(),
        2,
        "connecting and disconnecting each publish one event"
    );
    for event in &published {
        assert_eq!(event.event_type, "mcp/tools.changed");
        // 账本存业务属性；对外只有 `server` 的形状由读侧翻译给出（conversions 单测钉住）。
        assert_eq!(
            event.payload,
            json!({ "server_name": "test", "tool_count": event.payload["tool_count"] })
        );
    }

    // 再次断开一台已经断开的服务器不会重复发布：没有工具被注销。
    mcp.disconnect("test").await.unwrap();
    assert!(
        tools_changed_events(&mut events).await.is_empty(),
        "a server without tools does not announce a change"
    );
}

/// 客户端反复用同一个目录请求时，配置不重新加载，服务器也不会被重新连接。
///
/// 接口请求里带的目录就是客户端的工作目录，客户端会反复请求（例如刷新状态页）。
/// 每次都重新加载会打断还在建立中的连接，启动慢的服务器就永远连不上。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn requesting_the_same_directory_again_neither_reloads_nor_reconnects() {
    let first = TempDir::new().unwrap();
    write_project_config(first.path(), "first");
    let (_runtime, mcp, bus) = mount_mcp(first.path()).await;
    wait_until_connected(&mcp, "first").await;
    let mut events = bus.subscribe();

    // 服务启动时就在这个目录下：再请求一次，什么都不会发生。
    mcp.switch_directory(first.path().to_path_buf())
        .await
        .unwrap();
    assert!(
        tools_changed_events(&mut events).await.is_empty(),
        "requesting the current directory again must not reconnect servers"
    );

    // 换到另一个目录：原来的服务器被断开，新目录的服务器被连接，各发布一次。
    let second = TempDir::new().unwrap();
    write_project_config(second.path(), "second");
    mcp.switch_directory(second.path().to_path_buf())
        .await
        .unwrap();
    wait_until_connected(&mcp, "second").await;
    let published = tools_changed_events(&mut events).await;
    let servers: Vec<&str> = published
        .iter()
        .filter_map(|event| event.payload["server"].as_str())
        .collect();
    assert_eq!(servers, ["first", "second"], "{servers:?}");

    // 反复请求这个目录：已经连接的服务器保持连接，不重新握手。
    mcp.switch_directory(second.path().to_path_buf())
        .await
        .unwrap();
    mcp.switch_directory(second.path().to_path_buf())
        .await
        .unwrap();
    assert!(
        tools_changed_events(&mut events).await.is_empty(),
        "repeated requests for one directory must not reconnect servers"
    );
    let statuses = mcp.servers().await.unwrap();
    assert_eq!(statuses.len(), 1, "{statuses:?}");
    assert_eq!(statuses[0].name, "second");
    assert_eq!(statuses[0].state, McpServerState::Connected);
}
