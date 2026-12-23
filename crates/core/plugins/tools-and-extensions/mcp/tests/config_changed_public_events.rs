//! 持久保存的 MCP 配置有了变化时，本插件发布的公开事件经事件总线到达客户端。
//!
//! 通过 `mcp.add` 添加、通过 `mcp.remove` 删除一台持久保存的服务器各发布一次
//! `mcp.config_changed`，属性是 `action`、`name` 和 `scope`。只在会话内存里登记的
//! 服务器不改动配置文件，不发布这个事件（问题 #142）。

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
use mcp_contracts::{McpAddRequest, McpAddSource, McpScope, McpService, McpTransportConfig};
use serde_json::{Value, json};
use std::{num::NonZeroUsize, path::Path, sync::Arc, time::Duration};
use tempfile::TempDir;
use tokio::runtime::Handle;

/// 收集事件总线上的 `mcp.config_changed` 事件：静默一段时间后认为不再有新事件。
async fn config_changed_events(
    events: &mut tokio::sync::broadcast::Receiver<ServerEvent>,
) -> Vec<Value> {
    let mut published = Vec::new();
    let idle = Duration::from_millis(1500);
    loop {
        match tokio::time::timeout(idle, events.recv()).await {
            Ok(Ok(event)) => {
                // 事件名本身就是对外的名称，属性与对外的事件一致，读取时不经过翻译。
                if event.event_type == "mcp.config_changed" {
                    published.push(event.payload);
                }
            }
            Ok(Err(_)) | Err(_) => return published,
        }
    }
}

/// 装配事件总线和工具运行时，在 `directory` 下挂载 MCP 插件。返回的运行时要保留到
/// 测试结束，丢弃时插件随之卸载。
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

/// 一台测试服务器的添加请求，写在项目级配置里；`persist` 为 false 时只登记在内存里。
fn add_request(name: &str, persist: bool) -> McpAddRequest {
    let transport: McpTransportConfig =
        serde_json::from_value(support::stdio_server::server_config()).unwrap();
    McpAddRequest {
        name: name.to_owned(),
        source: McpAddSource::Config {
            transport,
            tool_overrides: Vec::new(),
        },
        scope: Some(McpScope::Project),
        overwrite: true,
        persist,
        session_id: None,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn adding_and_removing_a_saved_server_publish_the_public_config_changed_event() {
    let directory = TempDir::new().unwrap();
    let (_runtime, mcp, bus) = mount_mcp(directory.path()).await;
    let mut events = bus.subscribe();

    mcp.add(add_request("saved", true)).await.unwrap();
    mcp.remove("saved", None).await.unwrap();

    let published = config_changed_events(&mut events).await;
    assert_eq!(
        published,
        vec![
            json!({ "action": "added", "name": "saved", "scope": "project" }),
            json!({ "action": "removed", "name": "saved", "scope": "project" }),
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_server_kept_only_in_memory_does_not_publish_the_event() {
    let directory = TempDir::new().unwrap();
    let (_runtime, mcp, bus) = mount_mcp(directory.path()).await;
    let mut events = bus.subscribe();

    mcp.add(add_request("ephemeral", false)).await.unwrap();
    mcp.remove("ephemeral", Some(McpScope::Dynamic))
        .await
        .unwrap();

    assert!(
        config_changed_events(&mut events).await.is_empty(),
        "a server that is never written to a configuration file does not change the configuration"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refused_add_does_not_publish_the_event() {
    let directory = TempDir::new().unwrap();
    let (_runtime, mcp, bus) = mount_mcp(directory.path()).await;
    mcp.add(add_request("saved", true)).await.unwrap();
    let mut events = bus.subscribe();

    // 已有同名服务器而不允许覆盖：配置文件没有变化。
    let mut refused = add_request("saved", true);
    refused.overwrite = false;
    assert!(mcp.add(refused).await.is_err());
    assert!(config_changed_events(&mut events).await.is_empty());
}
