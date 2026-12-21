//! Behaviour of the refresh tool over a scripted MCP service.

use super::*;
use mcp_contracts::{
    McpAddOutcome, McpAddRequest, McpBackend, McpCapabilities, McpFuture, McpReadResult,
    McpRemovedServer, McpScope, McpServerState, McpServerStatus, McpToolInfo, McpToolResult,
};
use std::{collections::BTreeMap, sync::Mutex};

struct FakeBackend {
    servers: Vec<McpServerStatus>,
    tools: Mutex<BTreeMap<String, Vec<McpToolInfo>>>,
}

impl FakeBackend {
    fn new(servers: Vec<McpServerStatus>, tools: BTreeMap<String, Vec<McpToolInfo>>) -> Self {
        Self {
            servers,
            tools: Mutex::new(tools),
        }
    }
}

impl McpBackend for FakeBackend {
    fn servers(&self) -> McpFuture<'_, Vec<McpServerStatus>> {
        let servers = self.servers.clone();
        Box::pin(async move { Ok(servers) })
    }
    fn add(&self, _request: McpAddRequest) -> McpFuture<'_, McpAddOutcome> {
        unimplemented!("the refresh tool does not add servers")
    }
    fn remove(&self, _name: &str, _scope: Option<McpScope>) -> McpFuture<'_, McpRemovedServer> {
        unimplemented!("the refresh tool does not remove servers")
    }
    fn connect(&self, _name: &str) -> McpFuture<'_, McpServerStatus> {
        unimplemented!("the refresh tool does not connect servers")
    }
    fn disconnect(&self, _name: &str) -> McpFuture<'_, McpServerStatus> {
        unimplemented!("the refresh tool does not disconnect servers")
    }
    fn disconnect_all(&self) -> McpFuture<'_, usize> {
        unimplemented!("the refresh tool does not disconnect servers")
    }
    fn tools(&self) -> McpFuture<'_, Vec<McpToolInfo>> {
        unimplemented!("the refresh tool does not list tools")
    }
    fn refresh_tools(&self, server: &str) -> McpFuture<'_, Vec<McpToolInfo>> {
        let tools = self
            .tools
            .lock()
            .unwrap()
            .get(server)
            .cloned()
            .unwrap_or_default();
        Box::pin(async move { Ok(tools) })
    }
    fn list_resources(&self, _server: &str) -> McpFuture<'_, Vec<mcp_contracts::McpResourceInfo>> {
        unimplemented!("the refresh tool does not list resources")
    }
    fn read_resource(&self, _server: &str, _uri: &str) -> McpFuture<'_, McpReadResult> {
        unimplemented!("the refresh tool does not read resources")
    }
    fn call_tool(
        &self,
        _server: &str,
        _tool: &str,
        _arguments: serde_json::Value,
    ) -> McpFuture<'_, McpToolResult> {
        unimplemented!("the refresh tool does not call tools")
    }
    fn elicitations(&self) -> McpFuture<'_, Vec<mcp_contracts::McpElicitation>> {
        unimplemented!("the refresh tool does not use elicitations")
    }
    fn reply_elicitation(
        &self,
        _server: &str,
        _elicitation_id: Option<&str>,
        _action: mcp_contracts::ElicitationAction,
        _content: Option<serde_json::Value>,
    ) -> McpFuture<'_, ()> {
        unimplemented!("the refresh tool does not reply to elicitations")
    }
}

fn server(name: &str, state: McpServerState) -> McpServerStatus {
    McpServerStatus {
        name: name.to_owned(),
        state,
        error: None,
        scope: McpScope::User,
        origin: None,
        transport: None,
        config_path: None,
        tools: Vec::new(),
        authenticated: None,
        capabilities: McpCapabilities::default(),
    }
}

fn tool(name: &str) -> McpToolInfo {
    McpToolInfo {
        server: String::new(),
        name: name.to_owned(),
        description: String::new(),
        input_schema: serde_json::json!({}),
        read_only: false,
    }
}

fn snapshot(servers: &[(&str, &[&str])]) -> ToolSnapshot {
    let snapshot = ToolSnapshot::default();
    for (name, tools) in servers {
        snapshot.record(
            name,
            &tools
                .iter()
                .map(|tool| (*tool).to_owned())
                .collect::<Vec<_>>(),
        );
    }
    snapshot
}

#[tokio::test]
async fn reports_added_and_removed_names_against_the_previous_snapshot() {
    let backend = FakeBackend::new(
        vec![server("alpha", McpServerState::Connected)],
        BTreeMap::from([("alpha".to_owned(), vec![tool("search"), tool("fetch")])]),
    );
    let service = McpService::new(backend);
    let entries = execute(
        &service,
        &RefreshMcpTools::default(),
        &snapshot(&[("alpha", &["fetch", "old"])]),
    )
    .await
    .unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].status, RefreshStatus::Refreshed);
    assert_eq!(entries[0].current_tool_count, 2);
    assert_eq!(entries[0].added, ["search"]);
    assert_eq!(entries[0].removed, ["old"]);
}

#[tokio::test]
async fn a_disconnected_server_reports_its_previous_count() {
    let backend = FakeBackend::new(
        vec![server("alpha", McpServerState::NeedsAuth)],
        BTreeMap::new(),
    );
    let service = McpService::new(backend);
    let entries = execute(
        &service,
        &RefreshMcpTools::default(),
        &snapshot(&[("alpha", &["one", "two"])]),
    )
    .await
    .unwrap();
    assert_eq!(entries[0].status, RefreshStatus::NotConnected);
    assert_eq!(entries[0].current_tool_count, 2);
    assert!(entries[0].added.is_empty() && entries[0].removed.is_empty());
}

#[tokio::test]
async fn a_server_filter_names_a_missing_server() {
    let backend = FakeBackend::new(
        vec![server("alpha", McpServerState::Connected)],
        BTreeMap::new(),
    );
    let service = McpService::new(backend);
    let error = execute(
        &service,
        &RefreshMcpTools {
            server: Some("gamma".into()),
        },
        &ToolSnapshot::default(),
    )
    .await
    .unwrap_err();
    assert!(
        matches!(error, RefreshMcpToolsError::ServerNotFound { ref available, .. } if available == "alpha"),
        "got {error:?}"
    );
}

#[tokio::test]
async fn a_server_seen_for_the_first_time_reports_every_tool_as_added() {
    let backend = FakeBackend::new(
        vec![server("alpha", McpServerState::Connected)],
        BTreeMap::from([("alpha".to_owned(), vec![tool("search")])]),
    );
    let service = McpService::new(backend);
    let entries = execute(
        &service,
        &RefreshMcpTools::default(),
        &ToolSnapshot::default(),
    )
    .await
    .unwrap();
    assert_eq!(entries[0].current_tool_count, 1);
    // No previous snapshot means everything the server advertises is new to
    // this session; nothing can have been removed.
    assert_eq!(entries[0].added, ["search"]);
    assert!(entries[0].removed.is_empty());
}

#[tokio::test]
async fn a_repeated_refresh_reports_no_change() {
    let backend = FakeBackend::new(
        vec![server("alpha", McpServerState::Connected)],
        BTreeMap::from([("alpha".to_owned(), vec![tool("search")])]),
    );
    let service = McpService::new(backend);
    let snapshot = ToolSnapshot::default();
    execute(&service, &RefreshMcpTools::default(), &snapshot)
        .await
        .unwrap();
    let entries = execute(&service, &RefreshMcpTools::default(), &snapshot)
        .await
        .unwrap();
    assert_eq!(entries[0].status, RefreshStatus::Refreshed);
    assert!(entries[0].added.is_empty());
    assert!(entries[0].removed.is_empty());
}

#[test]
fn the_schemas_match_the_reference_shape() {
    assert_eq!(input_schema()["type"], "object");
    assert!(input_schema().get("required").is_none());
    assert_eq!(output_schema()["properties"]["servers"]["type"], "array");
    assert_eq!(
        output_schema()["properties"]["servers"]["items"]["properties"]["status"]["enum"],
        serde_json::json!(["refreshed", "not_connected", "error"])
    );
}
