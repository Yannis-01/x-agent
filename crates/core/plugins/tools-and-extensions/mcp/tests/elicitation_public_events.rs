//! MCP 问询事件由本插件登记后，经事件总线发布与迁移前形状一致的公开事件。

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
use cordis_plugin_sdk::{PreparedPlugin, Runtime};
use core_runtime_services::event_scopes::{EventScopesService, normalize_workspace};
use mcp_contracts::{
    ElicitationCompleted, ElicitationCompletedEvent, ElicitationMode, ElicitationOutcome,
    ElicitationRequested, ElicitationRequestedEvent, McpEvent,
};
use serde_json::json;
use std::{num::NonZeroUsize, sync::Arc, time::Duration};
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
async fn registers_elicitation_mappings_and_publishes_public_events() {
    let directory = TempDir::new().unwrap();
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
    mount_tools(&runtime).await;
    let mcp = context
        .plugin(
            McpPlugin,
            McpConfig::new(
                directory.path(),
                Arc::new(support::stdio_server::TestLauncher),
            ),
        )
        .await
        .unwrap();
    mcp.ready().await.unwrap();

    let workspace = normalize_workspace(
        &std::env::temp_dir()
            .join("mcp-elicitation-public-events-workspace")
            .to_string_lossy(),
    )
    .unwrap();
    let _session = scopes.0.bind_session("session", &workspace, 1).unwrap();
    let bus = context
        .get::<SseEventBusService>()
        .unwrap()
        .call(|service, _| service.clone())
        .unwrap();
    let mut events = bus.subscribe();

    let requested = ElicitationRequested {
        session_id: "session".into(),
        server_name: "asker".into(),
        elicitation_id: "ask-1".into(),
        mode: ElicitationMode::Form,
        message: "Which city?".into(),
        requested_schema: Some(json!({
            "type": "object",
            "properties": { "city": { "type": "string" } },
            "required": ["city"],
        })),
        url: None,
    };
    context
        .emit::<ElicitationRequestedEvent>(ElicitationRequestedEvent::envelope(
            "event-1".into(),
            "2026-01-01T00:00:00.000Z".into(),
            Some("session"),
            None,
            requested.clone(),
        ))
        .unwrap();
    let event = tokio::time::timeout(Duration::from_secs(5), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(event.event_type, "mcp.elicitation_request");
    assert_eq!(event.session_id.as_deref(), Some("session"));
    assert_eq!(event.parent_session_id, None);
    assert_eq!(event.payload, requested.public_payload());

    let completed = ElicitationCompleted {
        session_id: "session".into(),
        server_name: "asker".into(),
        elicitation_id: "ask-1".into(),
        outcome: ElicitationOutcome::Accept,
        content: Some(json!({ "city": "Shanghai" })),
    };
    context
        .emit::<ElicitationCompletedEvent>(ElicitationCompletedEvent::envelope(
            "event-2".into(),
            "2026-01-01T00:00:01.000Z".into(),
            Some("session"),
            None,
            completed.clone(),
        ))
        .unwrap();
    let event = tokio::time::timeout(Duration::from_secs(5), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(event.event_type, "mcp.elicitation_complete");
    assert_eq!(event.session_id.as_deref(), Some("session"));
    assert_eq!(event.parent_session_id, None);
    assert_eq!(event.payload, completed.public_payload());

    // 没有会话归属的问询按工作区路由到其中已绑定的会话。
    let orphan = ElicitationRequested {
        session_id: String::new(),
        server_name: "asker".into(),
        elicitation_id: "ask-2".into(),
        mode: ElicitationMode::Form,
        message: "Which city?".into(),
        requested_schema: None,
        url: None,
    };
    context
        .emit::<ElicitationRequestedEvent>(ElicitationRequestedEvent::envelope(
            "event-3".into(),
            "2026-01-01T00:00:02.000Z".into(),
            None,
            Some(workspace.as_str()),
            orphan.clone(),
        ))
        .unwrap();
    let event = tokio::time::timeout(Duration::from_secs(5), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(event.event_type, "mcp.elicitation_request");
    assert_eq!(event.session_id.as_deref(), Some("session"));
    assert_eq!(event.parent_session_id, None);
    assert_eq!(event.payload, orphan.public_payload());
}
