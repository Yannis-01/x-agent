//! Behaviour of the list tool over a scripted MCP service.

use super::*;
use mcp_contracts::{
    McpAddOutcome, McpAddRequest, McpBackend, McpCapabilities, McpError, McpFuture,
    McpRemovedServer, McpResourceInfo, McpScope, McpServerState, McpServerStatus, McpToolInfo,
    McpToolResult,
};
use std::{collections::BTreeMap, sync::Mutex};

/// A backend that answers per server and can be told which servers fail.
struct FakeBackend {
    servers: Vec<McpServerStatus>,
    resources: Mutex<BTreeMap<String, Vec<McpResourceInfo>>>,
    failing: Mutex<Vec<String>>,
}

impl FakeBackend {
    fn new(
        servers: Vec<McpServerStatus>,
        resources: BTreeMap<String, Vec<McpResourceInfo>>,
    ) -> Self {
        Self {
            servers,
            resources: Mutex::new(resources),
            failing: Mutex::new(Vec::new()),
        }
    }

    fn failing(self, servers: &[&str]) -> Self {
        *self.failing.lock().unwrap() = servers.iter().map(|s| (*s).to_owned()).collect();
        self
    }
}

impl McpBackend for FakeBackend {
    fn servers(&self) -> McpFuture<'_, Vec<McpServerStatus>> {
        let servers = self.servers.clone();
        Box::pin(async move { Ok(servers) })
    }
    fn add(&self, _request: McpAddRequest) -> McpFuture<'_, McpAddOutcome> {
        unimplemented!("the list tool does not add servers")
    }
    fn remove(&self, _name: &str, _scope: Option<McpScope>) -> McpFuture<'_, McpRemovedServer> {
        unimplemented!("the list tool does not remove servers")
    }
    fn connect(&self, _name: &str) -> McpFuture<'_, McpServerStatus> {
        unimplemented!("the list tool does not connect servers")
    }
    fn disconnect(&self, _name: &str) -> McpFuture<'_, McpServerStatus> {
        unimplemented!("the list tool does not disconnect servers")
    }
    fn disconnect_all(&self) -> McpFuture<'_, usize> {
        unimplemented!("the list tool does not disconnect servers")
    }
    fn tools(&self) -> McpFuture<'_, Vec<McpToolInfo>> {
        unimplemented!("the list tool does not list tools")
    }
    fn list_resources(&self, server: &str) -> McpFuture<'_, Vec<McpResourceInfo>> {
        let server = server.to_owned();
        let fail = self.failing.lock().unwrap().contains(&server);
        let resources = self
            .resources
            .lock()
            .unwrap()
            .get(&server)
            .cloned()
            .unwrap_or_default();
        Box::pin(async move {
            if fail {
                Err(McpError::ListFailed(server, "scripted".to_owned()))
            } else {
                Ok(resources)
            }
        })
    }
    fn call_tool(
        &self,
        _server: &str,
        _tool: &str,
        _arguments: serde_json::Value,
    ) -> McpFuture<'_, McpToolResult> {
        unimplemented!("the list tool does not call tools")
    }
    fn elicitations(&self) -> McpFuture<'_, Vec<mcp_contracts::McpElicitation>> {
        unimplemented!("the list tool does not use elicitations")
    }
    fn reply_elicitation(
        &self,
        _server: &str,
        _elicitation_id: Option<&str>,
        _action: mcp_contracts::ElicitationAction,
        _content: Option<serde_json::Value>,
    ) -> McpFuture<'_, ()> {
        unimplemented!("the list tool does not reply to elicitations")
    }
}

fn server(name: &str, state: McpServerState, resources: bool) -> McpServerStatus {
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
        capabilities: McpCapabilities {
            resources,
            ..Default::default()
        },
    }
}

fn resource(uri: &str, name: &str) -> McpResourceInfo {
    McpResourceInfo {
        server: "alpha".to_owned(),
        uri: uri.to_owned(),
        name: name.to_owned(),
        mime_type: Some("text/plain".into()),
        description: None,
    }
}

#[tokio::test]
async fn lists_the_resources_of_every_connected_server() {
    let backend = FakeBackend::new(
        vec![server("alpha", McpServerState::Connected, true)],
        BTreeMap::from([(
            "alpha".to_owned(),
            vec![resource("mem://a", "a"), resource("mem://b", "b")],
        )]),
    );
    let service = McpService::new(backend);
    let listed = execute(&service, &ListMcpResources::default())
        .await
        .unwrap();
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0]["server"], "alpha");
    assert_eq!(listed[0]["uri"], "mem://a");
}

#[tokio::test]
async fn a_server_filter_returns_only_that_server() {
    let backend = FakeBackend::new(
        vec![
            server("alpha", McpServerState::Connected, true),
            server("beta", McpServerState::Connected, true),
        ],
        BTreeMap::from([
            ("alpha".to_owned(), vec![resource("mem://a", "a")]),
            ("beta".to_owned(), vec![resource("mem://b", "b")]),
        ]),
    );
    let service = McpService::new(backend);
    let listed = execute(
        &service,
        &ListMcpResources {
            server: Some("beta".into()),
        },
    )
    .await
    .unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0]["server"], "beta");
}

#[tokio::test]
async fn skips_a_server_that_is_not_connected() {
    let backend = FakeBackend::new(
        vec![server("alpha", McpServerState::Pending, true)],
        BTreeMap::from([("alpha".to_owned(), vec![resource("mem://a", "a")])]),
    );
    let service = McpService::new(backend);
    let listed = execute(&service, &ListMcpResources::default())
        .await
        .unwrap();
    assert!(listed.is_empty(), "a pending server contributes nothing");
}

#[tokio::test]
async fn one_failing_server_does_not_sink_the_result() {
    let backend = FakeBackend::new(
        vec![
            server("alpha", McpServerState::Connected, true),
            server("beta", McpServerState::Connected, true),
        ],
        BTreeMap::from([
            ("alpha".to_owned(), vec![resource("mem://a", "a")]),
            ("beta".to_owned(), vec![resource("mem://b", "b")]),
        ]),
    )
    .failing(&["alpha"]);
    let service = McpService::new(backend);
    let listed = execute(&service, &ListMcpResources::default())
        .await
        .unwrap();
    assert_eq!(listed.len(), 1, "only the failing server is skipped");
    assert_eq!(listed[0]["server"], "beta");
}

#[tokio::test]
async fn a_named_server_that_does_not_exist_is_a_caller_error() {
    let backend = FakeBackend::new(
        vec![server("alpha", McpServerState::Connected, true)],
        BTreeMap::new(),
    );
    let service = McpService::new(backend);
    let error = execute(
        &service,
        &ListMcpResources {
            server: Some("gamma".into()),
        },
    )
    .await
    .unwrap_err();
    match error {
        ListMcpResourcesError::ServerNotFound {
            requested,
            available,
        } => {
            assert_eq!(requested, "gamma");
            assert_eq!(available, "alpha");
        }
        other => panic!("unexpected error: {other}"),
    }
}

#[tokio::test]
async fn the_available_list_is_none_when_no_server_exists() {
    let service = McpService::new(FakeBackend::new(Vec::new(), BTreeMap::new()));
    let error = execute(
        &service,
        &ListMcpResources {
            server: Some("gamma".into()),
        },
    )
    .await
    .unwrap_err();
    assert!(
        matches!(error, ListMcpResourcesError::ServerNotFound { available, .. } if available == "none")
    );
}

#[test]
fn the_schemas_match_the_reference_shape() {
    assert_eq!(input_schema()["type"], "object");
    assert_eq!(input_schema()["properties"]["server"]["type"], "string");
    assert!(input_schema().get("required").is_none());
    assert_eq!(output_schema()["type"], "array");
    assert_eq!(
        output_schema()["items"]["required"],
        serde_json::json!(["uri", "name", "server"])
    );
}

#[test]
fn the_description_is_the_reference_text() {
    assert_eq!(
        describe(),
        "Retrieve available resources from configured MCP servers. \
         Each returned resource carries the standard MCP resource fields plus a 'server' field \
         identifying which server it belongs to.\n\n\
         Parameters:\n\
         - server (optional): the name of a specific MCP server to list resources from. \
         When omitted, resources from every server are returned."
    );
}
