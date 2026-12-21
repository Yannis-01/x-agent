//! Behaviour of the read tool over a scripted MCP service.

use super::*;
use mcp_contracts::{
    McpAddOutcome, McpAddRequest, McpBackend, McpCapabilities, McpFuture, McpReadResult,
    McpRemovedServer, McpResourceContent, McpScope, McpServerState, McpServerStatus, McpToolInfo,
    McpToolResult,
};
use std::sync::Mutex;

struct FakeBackend {
    servers: Vec<McpServerStatus>,
    contents: Mutex<Vec<McpResourceContent>>,
}

impl FakeBackend {
    fn new(servers: Vec<McpServerStatus>, contents: Vec<McpResourceContent>) -> Self {
        Self {
            servers,
            contents: Mutex::new(contents),
        }
    }
}

impl McpBackend for FakeBackend {
    fn servers(&self) -> McpFuture<'_, Vec<McpServerStatus>> {
        let servers = self.servers.clone();
        Box::pin(async move { Ok(servers) })
    }
    fn add(&self, _request: McpAddRequest) -> McpFuture<'_, McpAddOutcome> {
        unimplemented!("the read tool does not add servers")
    }
    fn remove(&self, _name: &str, _scope: Option<McpScope>) -> McpFuture<'_, McpRemovedServer> {
        unimplemented!("the read tool does not remove servers")
    }
    fn connect(&self, _name: &str) -> McpFuture<'_, McpServerStatus> {
        unimplemented!("the read tool does not connect servers")
    }
    fn disconnect(&self, _name: &str) -> McpFuture<'_, McpServerStatus> {
        unimplemented!("the read tool does not disconnect servers")
    }
    fn disconnect_all(&self) -> McpFuture<'_, usize> {
        unimplemented!("the read tool does not disconnect servers")
    }
    fn tools(&self) -> McpFuture<'_, Vec<McpToolInfo>> {
        unimplemented!("the read tool does not list tools")
    }
    fn list_resources(&self, _server: &str) -> McpFuture<'_, Vec<mcp_contracts::McpResourceInfo>> {
        unimplemented!("the read tool does not list")
    }
    fn read_resource(&self, _server: &str, _uri: &str) -> McpFuture<'_, McpReadResult> {
        let contents = self.contents.lock().unwrap().clone();
        Box::pin(async move { Ok(McpReadResult { contents }) })
    }
    fn call_tool(
        &self,
        _server: &str,
        _tool: &str,
        _arguments: serde_json::Value,
    ) -> McpFuture<'_, McpToolResult> {
        unimplemented!("the read tool does not call tools")
    }
    fn elicitations(&self) -> McpFuture<'_, Vec<mcp_contracts::McpElicitation>> {
        unimplemented!("the read tool does not use elicitations")
    }
    fn reply_elicitation(
        &self,
        _server: &str,
        _elicitation_id: Option<&str>,
        _action: mcp_contracts::ElicitationAction,
        _content: Option<serde_json::Value>,
    ) -> McpFuture<'_, ()> {
        unimplemented!("the read tool does not reply to elicitations")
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

fn text_content(uri: &str, text: &str) -> McpResourceContent {
    McpResourceContent {
        uri: uri.to_owned(),
        mime_type: Some("text/plain".into()),
        text: Some(text.to_owned()),
        blob: None,
    }
}

fn input() -> ReadMcpResource {
    ReadMcpResource {
        server: "alpha".into(),
        uri: "mem://doc".into(),
    }
}

#[tokio::test]
async fn text_content_is_passed_through() {
    let backend = FakeBackend::new(
        vec![server("alpha", McpServerState::Connected, true)],
        vec![text_content("mem://doc", "hello")],
    );
    let service = McpService::new(backend);
    let contents = execute(&service, &input(), None).await.unwrap();
    assert_eq!(contents.len(), 1);
    assert_eq!(contents[0].text.as_deref(), Some("hello"));
    assert_eq!(contents[0].blob_saved_to, None);
}

#[tokio::test]
async fn a_missing_server_names_the_available_ones() {
    let backend = FakeBackend::new(
        vec![server("alpha", McpServerState::Connected, true)],
        Vec::new(),
    );
    let service = McpService::new(backend);
    let error = execute(
        &service,
        &ReadMcpResource {
            server: "gamma".into(),
            uri: "mem://doc".into(),
        },
        None,
    )
    .await
    .unwrap_err();
    match error {
        ReadMcpResourceError::ServerNotFound { available, .. } => assert_eq!(available, "alpha"),
        other => panic!("unexpected error: {other}"),
    }
}

#[tokio::test]
async fn a_disconnected_server_is_its_own_error() {
    let backend = FakeBackend::new(
        vec![server("alpha", McpServerState::Pending, true)],
        Vec::new(),
    );
    let service = McpService::new(backend);
    let error = execute(&service, &input(), None).await.unwrap_err();
    assert!(
        matches!(error, ReadMcpResourceError::ServerNotConnected(ref name) if name == "alpha"),
        "got {error:?}"
    );
}

#[tokio::test]
async fn a_server_without_resources_capability_is_its_own_error() {
    let backend = FakeBackend::new(
        vec![server("alpha", McpServerState::Connected, false)],
        Vec::new(),
    );
    let service = McpService::new(backend);
    let error = execute(&service, &input(), None).await.unwrap_err();
    assert!(
        matches!(error, ReadMcpResourceError::ResourcesUnsupported(ref name) if name == "alpha"),
        "got {error:?}"
    );
}

#[tokio::test]
async fn an_item_without_text_or_blob_is_metadata_only() {
    let backend = FakeBackend::new(
        vec![server("alpha", McpServerState::Connected, true)],
        vec![McpResourceContent {
            uri: "mem://doc".into(),
            mime_type: Some("application/octet-stream".into()),
            text: None,
            blob: None,
        }],
    );
    let service = McpService::new(backend);
    let contents = execute(&service, &input(), None).await.unwrap();
    assert_eq!(contents[0].text, None);
    assert_eq!(contents[0].blob_saved_to, None);
    assert_eq!(
        contents[0].mime_type.as_deref(),
        Some("application/octet-stream")
    );
}

#[tokio::test]
async fn without_a_sink_a_blob_degrades_to_an_explanation() {
    let backend = FakeBackend::new(
        vec![server("alpha", McpServerState::Connected, true)],
        vec![McpResourceContent {
            uri: "mem://doc".into(),
            mime_type: Some("image/png".into()),
            text: None,
            blob: Some(base64::engine::general_purpose::STANDARD.encode([1, 2, 3])),
        }],
    );
    let service = McpService::new(backend);
    let contents = execute(&service, &input(), None).await.unwrap();
    assert!(contents[0].blob_saved_to.is_none());
    assert!(
        contents[0]
            .text
            .as_deref()
            .unwrap()
            .starts_with("Binary content could not be saved to disk"),
        "got {:?}",
        contents[0].text
    );
}

#[tokio::test]
async fn with_a_sink_a_blob_is_written_and_reported_by_path() {
    use std::sync::Arc;

    let directory = tempfile::tempdir().unwrap();
    let storage = Arc::new(storage_contracts::services::StorageService::new(
        Arc::new(
            codeagent_plugin_storage::LocalSqliteBackend::new(
                codeagent_plugin_storage::StorageConfig::default(),
            )
            .unwrap(),
        ),
        Arc::new(
            codeagent_plugin_storage::LocalJsonlBackend::new(
                codeagent_plugin_storage::StorageConfig::default(),
            )
            .unwrap(),
        ),
        Arc::new(
            codeagent_plugin_storage::LocalFileBackend::new(
                codeagent_plugin_storage::StorageConfig::default(),
            )
            .unwrap(),
        ),
    ));
    let sink = BlobSink::new(Arc::clone(&storage), directory.path());
    let backend = FakeBackend::new(
        vec![server("alpha", McpServerState::Connected, true)],
        vec![McpResourceContent {
            uri: "mem://doc".into(),
            mime_type: Some("image/png".into()),
            text: None,
            blob: Some(base64::engine::general_purpose::STANDARD.encode([1, 2, 3])),
        }],
    );
    let service = McpService::new(backend);
    let contents = execute(&service, &input(), Some(&sink)).await.unwrap();
    let path = contents[0].blob_saved_to.as_deref().expect("a saved path");
    assert!(path.ends_with(".png"), "got {path}");
    assert_eq!(std::fs::read(path).unwrap(), [1, 2, 3]);
    assert!(
        contents[0]
            .text
            .as_deref()
            .unwrap()
            .starts_with("[Resource from alpha at mem://doc]"),
        "got {:?}",
        contents[0].text
    );
}

#[test]
fn the_schemas_match_the_reference_shape() {
    assert_eq!(
        input_schema()["required"],
        serde_json::json!(["server", "uri"])
    );
    assert_eq!(output_schema()["type"], "object");
    assert_eq!(
        output_schema()["properties"]["contents"]["items"]["properties"]["blobSavedTo"]["type"],
        "string"
    );
}
