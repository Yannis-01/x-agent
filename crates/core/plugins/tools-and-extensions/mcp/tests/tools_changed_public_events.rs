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
use std::{num::NonZeroUsize, sync::Arc, time::Duration};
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn connecting_and_disconnecting_publish_the_public_tools_changed_event() {
    let directory = TempDir::new().unwrap();
    std::fs::write(
        directory.path().join(".mcp.json"),
        json!({ "mcpServers": { "test": support::stdio_server::server_config() } }).to_string(),
    )
    .unwrap();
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
            McpConfig::new(
                directory.path(),
                Arc::new(support::stdio_server::TestLauncher),
            )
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
