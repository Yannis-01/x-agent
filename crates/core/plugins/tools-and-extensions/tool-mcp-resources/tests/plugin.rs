//! Registration behaviour of the MCP resource tools.
//!
//! The tests drive [`register`] against a real Tool Runtime mounted through its
//! provider plugin. The three tools declare themselves deferrable, so the tests
//! also check that a session sees them only after it discovers them.
//! Invocation belongs to the Tool Runtime and is not exercised here.

use codeagent_plugin_tool_mcp_resources::{
    LIST_MCP_RESOURCES_TOOL_NAME, McpResourcesConfig, READ_MCP_RESOURCE_TOOL_NAME,
    REFRESH_MCP_TOOLS_TOOL_NAME,
};
use codeagent_plugin_tool_runtime::{
    ToolRuntimeHost, ToolRuntimeProviderPlugin, ToolSessionDiscoveryService,
};
use cordis_plugin_sdk::{PreparedPlugin, Runtime, ServiceVisibility, sdk::PropertyContextExt};
use mcp_contracts::{
    McpAddOutcome, McpAddRequest, McpBackend, McpError, McpFuture, McpReadResult, McpRemovedServer,
    McpScope, McpServerStatus, McpService, McpToolInfo, McpToolResult,
};
use observability_service_contracts::OperationRecorder;
use std::{num::NonZeroUsize, sync::OnceLock, time::Duration};
use tool_execution_contracts::{
    ToolAccessPolicy, ToolAuthority, ToolCatalog, ToolEffect, ToolRegistrationOptions,
    ToolRuntimeService,
};

struct NoMcp;

impl McpBackend for NoMcp {
    fn servers(&self) -> McpFuture<'_, Vec<McpServerStatus>> {
        Box::pin(async move { Ok(Vec::new()) })
    }
    fn add(&self, _request: McpAddRequest) -> McpFuture<'_, McpAddOutcome> {
        unimplemented!("no MCP service is present")
    }
    fn remove(&self, _name: &str, _scope: Option<McpScope>) -> McpFuture<'_, McpRemovedServer> {
        unimplemented!("no MCP service is present")
    }
    fn connect(&self, _name: &str) -> McpFuture<'_, McpServerStatus> {
        unimplemented!("no MCP service is present")
    }
    fn disconnect(&self, _name: &str) -> McpFuture<'_, McpServerStatus> {
        unimplemented!("no MCP service is present")
    }
    fn disconnect_all(&self) -> McpFuture<'_, usize> {
        unimplemented!("no MCP service is present")
    }
    fn tools(&self) -> McpFuture<'_, Vec<McpToolInfo>> {
        Box::pin(async move { Ok(Vec::new()) })
    }
    fn list_resources(&self, _server: &str) -> McpFuture<'_, Vec<mcp_contracts::McpResourceInfo>> {
        Box::pin(async move { Ok(Vec::new()) })
    }
    fn read_resource(&self, _server: &str, _uri: &str) -> McpFuture<'_, McpReadResult> {
        Box::pin(async move { Err(McpError::Unavailable("no MCP service".to_owned())) })
    }
    fn call_tool(
        &self,
        _server: &str,
        _tool: &str,
        _arguments: serde_json::Value,
    ) -> McpFuture<'_, McpToolResult> {
        unimplemented!("no MCP service is present")
    }
    fn refresh_tools(&self, _server: &str) -> McpFuture<'_, Vec<McpToolInfo>> {
        Box::pin(async move { Ok(Vec::new()) })
    }
    fn elicitations(&self) -> McpFuture<'_, Vec<mcp_contracts::McpElicitation>> {
        unimplemented!("no MCP service is present")
    }
    fn reply_elicitation(
        &self,
        _server: &str,
        _elicitation_id: Option<&str>,
        _action: mcp_contracts::ElicitationAction,
        _content: Option<serde_json::Value>,
    ) -> McpFuture<'_, ()> {
        unimplemented!("no MCP service is present")
    }
}

/// A limit profile sized for a single-tool test runtime.
fn limits() -> codeagent_plugin_tool_runtime::ToolRuntimeLimits {
    let n = |v| NonZeroUsize::new(v).unwrap();
    codeagent_plugin_tool_runtime::ToolRuntimeLimits {
        max_json_depth: n(32),
        cancellation_poll: Duration::from_millis(2),
        progress_interval: Duration::from_millis(20),
        governance_timeout: Some(Duration::from_secs(2)),
    }
}

/// One bounded process-lifetime recorder shared by the tests in this file.
fn test_recorder() -> OperationRecorder {
    static HOST: OnceLock<codeagent_plugin_observability_service::OperationRecordsHost> =
        OnceLock::new();
    HOST.get_or_init(|| {
        let n = |v| NonZeroUsize::new(v).unwrap();
        codeagent_plugin_observability_service::OperationRecordsHost::new(
            codeagent_plugin_observability_service::OperationRecordLimits {
                max_operations: n(256),
                max_active: n(128),
                max_marks: n(32),
                max_query: n(256),
                max_storage_bytes: n(4 * 1024 * 1024),
            },
        )
        .unwrap()
    })
    .recorder()
}

/// A real Tool Runtime plus the access policy of one session.
struct Mounted {
    /// Keeps the runtime alive for as long as the tools are used.
    _runtime: Runtime,
    runtime: std::sync::Arc<ToolRuntimeService>,
    discovery: std::sync::Arc<ToolSessionDiscoveryService>,
    authority: std::sync::Arc<ToolAuthority>,
    access: ToolAccessPolicy,
}

/// Mount the real Tool Runtime through its provider plugin.
async fn mount() -> Mounted {
    let authority = std::sync::Arc::new(ToolAuthority::new());
    let host = std::sync::Arc::new(
        ToolRuntimeHost::new(
            std::sync::Arc::clone(&authority),
            limits(),
            tokio::runtime::Handle::current(),
            test_recorder(),
        )
        .unwrap(),
    );
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    root.spawn(PreparedPlugin::prepare(ToolRuntimeProviderPlugin, host).unwrap())
        .await
        .unwrap();
    let service = root
        .reflect()
        .get::<ToolRuntimeService>(ServiceVisibility::Published)
        .ok()
        .flatten()
        .unwrap();
    let discovery = root
        .reflect()
        .get::<ToolSessionDiscoveryService>(ServiceVisibility::Published)
        .ok()
        .flatten()
        .unwrap();
    let caller = authority
        .caller("agent".into(), "session".into(), Vec::new())
        .unwrap();
    let access =
        ToolAccessPolicy::new(caller, authority.root_scope(), None, Default::default()).unwrap();
    Mounted {
        _runtime: runtime,
        runtime: service,
        discovery,
        authority,
        access,
    }
}

fn config(authority: &ToolAuthority) -> McpResourcesConfig {
    McpResourcesConfig::new(
        authority.root_scope(),
        ToolRegistrationOptions::new(
            tool_execution_contracts::ToolRegistrationOwner::new(),
            tool_execution_contracts::ToolSourceId::new("codeagent/tool/mcp-resources")
                .expect("valid tool source"),
        ),
    )
}

/// Names of the deferrable tools one session can discover, in stable order.
fn deferrable_names(mounted: &Mounted) -> Vec<String> {
    mounted
        .discovery
        .deferred(&mounted.access)
        .unwrap()
        .into_iter()
        .map(|tool| tool.info.schema.name.to_string())
        .collect()
}

/// Names of the tools one session is shown before it discovers anything.
fn listed_names(mounted: &Mounted) -> Vec<String> {
    let mut query = tool_execution_contracts::ToolSchemaQuery::new(mounted.access.clone());
    query.defer_loading = true;
    mounted
        .runtime
        .schemas(&query)
        .unwrap()
        .into_infos()
        .into_iter()
        .map(|info| info.schema.name.to_string())
        .collect()
}

#[tokio::test]
async fn registers_three_deferrable_tools_on_the_host_scope() {
    let mounted = mount().await;
    let _owned = codeagent_plugin_tool_mcp_resources::register(
        &mounted.runtime,
        &mounted.discovery,
        &config(&mounted.authority),
        McpService::new(NoMcp),
    )
    .unwrap();

    // The tools are deferrable: a session that has discovered nothing is not
    // shown them, and all three are offered to discovery.
    assert!(listed_names(&mounted).is_empty());
    assert_eq!(
        deferrable_names(&mounted),
        [
            LIST_MCP_RESOURCES_TOOL_NAME,
            READ_MCP_RESOURCE_TOOL_NAME,
            REFRESH_MCP_TOOLS_TOOL_NAME,
        ]
    );
    let effects: Vec<_> = mounted
        .discovery
        .deferred(&mounted.access)
        .unwrap()
        .into_iter()
        .map(|tool| tool.info.effect)
        .collect();
    assert!(effects.iter().all(|effect| *effect == ToolEffect::ReadOnly));
}

#[tokio::test]
async fn dropping_the_receipts_unregisters_every_tool() {
    let mounted = mount().await;
    let owned = codeagent_plugin_tool_mcp_resources::register(
        &mounted.runtime,
        &mounted.discovery,
        &config(&mounted.authority),
        McpService::new(NoMcp),
    )
    .unwrap();
    assert_eq!(deferrable_names(&mounted).len(), 3);

    drop(owned);

    assert!(deferrable_names(&mounted).is_empty());
}
