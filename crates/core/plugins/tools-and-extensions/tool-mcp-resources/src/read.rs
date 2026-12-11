//! `ReadMcpResourceTool`: read one resource from a connected MCP server.
//!
//! The three preflight checks mirror the reference implementation: the server
//! must exist, be connected and have declared the `resources` capability, each
//! with its own error so the model can tell which correction to make. Binary
//! content is written to disk before it can reach the model; the base64 blob
//! itself never enters the result.

use base64::Engine;
use mcp_contracts::{McpError, McpResourceContent, McpServerState, McpService};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{path::PathBuf, sync::Arc};
use tool_execution_contracts::{ToolName, ToolRuntimeError};

pub const READ_MCP_RESOURCE_TOOL_NAME: &str = "ReadMcpResourceTool";

/// `server` and `uri` are both required.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReadMcpResource {
    pub server: String,
    pub uri: String,
}

/// Model-visible description, kept byte-stable for prompt caching.
pub fn describe() -> &'static str {
    "\nReads a specific resource from an MCP server.\n- server: The name of the MCP server to read from\n- uri: The URI of the resource to read\n\nUsage examples:\n- Read a resource from a server: `readMcpResource({ server: \"myserver\", uri: \"my-resource-uri\" })`\n"
}

pub fn input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "server": { "type": "string", "description": "The MCP server name" },
            "uri": { "type": "string", "description": "The resource URI to read" }
        },
        "required": ["server", "uri"],
        "additionalProperties": false
    })
}

pub fn output_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "contents": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "uri": { "type": "string", "description": "Resource URI" },
                        "mimeType": { "type": "string", "description": "MIME type of the content" },
                        "text": { "type": "string", "description": "Text content of the resource" },
                        "blobSavedTo": { "type": "string", "description": "Path where binary blob content was saved" }
                    },
                    "required": ["uri"],
                    "additionalProperties": false
                }
            }
        },
        "required": ["contents"],
        "additionalProperties": false
    })
}

#[derive(Debug, thiserror::Error)]
pub enum ReadMcpResourceError {
    #[error("Server {requested:?} not found. Available servers: {available}")]
    ServerNotFound {
        requested: String,
        available: String,
    },
    #[error("Server {0:?} is not connected")]
    ServerNotConnected(String),
    #[error("Server {0:?} does not support resources")]
    ResourcesUnsupported(String),
    #[error(transparent)]
    Runtime(#[from] ToolRuntimeError),
}

impl From<ReadMcpResourceError> for ToolRuntimeError {
    fn from(error: ReadMcpResourceError) -> Self {
        let name = || {
            ToolName::new(READ_MCP_RESOURCE_TOOL_NAME)
                .expect("READ_MCP_RESOURCE_TOOL_NAME is a valid tool name")
        };
        match error {
            ReadMcpResourceError::ServerNotFound {
                requested,
                available,
            } => ToolRuntimeError::InvalidInput {
                name: name(),
                detail: format!("Server {requested:?} not found. Available servers: {available}"),
            },
            ReadMcpResourceError::ServerNotConnected(server) => ToolRuntimeError::Execution {
                detail: format!("Server {server:?} is not connected"),
            },
            ReadMcpResourceError::ResourcesUnsupported(server) => ToolRuntimeError::Execution {
                detail: format!("Server {server:?} does not support resources"),
            },
            ReadMcpResourceError::Runtime(error) => error,
        }
    }
}

fn parse(value: &Value) -> Result<ReadMcpResource, ToolRuntimeError> {
    serde_json::from_value(value.clone()).map_err(|error| ToolRuntimeError::InvalidInput {
        name: ToolName::new(READ_MCP_RESOURCE_TOOL_NAME)
            .expect("READ_MCP_RESOURCE_TOOL_NAME is a valid tool name"),
        detail: error.to_string(),
    })
}

/// One content item as the tool reports it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceContent {
    pub uri: String,
    #[serde(rename = "mimeType", default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(
        rename = "blobSavedTo",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub blob_saved_to: Option<String>,
}

/// Where a binary blob is written. The directory belongs to the caller.
#[derive(Clone)]
pub struct BlobSink {
    storage: Arc<storage_contracts::services::StorageService>,
    directory: PathBuf,
}

impl BlobSink {
    pub fn new(
        storage: Arc<storage_contracts::services::StorageService>,
        directory: impl Into<PathBuf>,
    ) -> Self {
        Self {
            storage,
            directory: directory.into(),
        }
    }

    /// Write `bytes` and return the path it was written to.
    pub async fn persist(
        &self,
        bytes: Vec<u8>,
        mime_type: Option<&str>,
        persist_id: &str,
    ) -> Result<PathBuf, String> {
        let path = self
            .directory
            .join(format!("{persist_id}{}", extension(mime_type)));
        self.storage
            .save_file(path.clone(), bytes)
            .await
            .map(|_| path)
            .map_err(|error| error.to_string())
    }
}

/// A stable file extension for common MIME types; `.bin` otherwise.
fn extension(mime_type: Option<&str>) -> &'static str {
    match mime_type.map(|value| value.split(';').next().unwrap_or("").trim()) {
        Some("image/png") => ".png",
        Some("image/jpeg") => ".jpg",
        Some("image/gif") => ".gif",
        Some("image/webp") => ".webp",
        Some("image/svg+xml") => ".svg",
        Some("application/pdf") => ".pdf",
        Some("text/plain") => ".txt",
        Some("application/json") => ".json",
        _ => ".bin",
    }
}

/// Read one resource.
///
/// With no sink, a binary item degrades to a text explanation instead of
/// failing the whole read.
pub async fn execute(
    service: &McpService,
    input: &ReadMcpResource,
    sink: Option<&BlobSink>,
) -> Result<Vec<ResourceContent>, ReadMcpResourceError> {
    let servers = service.servers().await.unwrap_or_default();
    let available = available_names(&servers);
    let server = servers
        .into_iter()
        .find(|server| server.name == input.server)
        .ok_or_else(|| ReadMcpResourceError::ServerNotFound {
            requested: input.server.clone(),
            available,
        })?;
    if server.state != McpServerState::Connected {
        return Err(ReadMcpResourceError::ServerNotConnected(
            input.server.clone(),
        ));
    }
    if !server.capabilities.resources {
        return Err(ReadMcpResourceError::ResourcesUnsupported(
            input.server.clone(),
        ));
    }
    let result = service
        .read_resource(&input.server, &input.uri)
        .await
        .map_err(|error| ReadMcpResourceError::Runtime(to_runtime_error(error)))?;
    let mut contents = Vec::with_capacity(result.contents.len());
    for (index, item) in result.contents.into_iter().enumerate() {
        contents.push(content_item(&input.server, &input.uri, index, item, sink).await);
    }
    Ok(contents)
}

async fn content_item(
    server: &str,
    requested_uri: &str,
    index: usize,
    item: McpResourceContent,
    sink: Option<&BlobSink>,
) -> ResourceContent {
    if let Some(text) = item.text {
        return ResourceContent {
            uri: item.uri,
            mime_type: item.mime_type,
            text: Some(text),
            blob_saved_to: None,
        };
    }
    let Some(blob) = item.blob.filter(|blob| !blob.is_empty()) else {
        return ResourceContent {
            uri: item.uri,
            mime_type: item.mime_type,
            text: None,
            blob_saved_to: None,
        };
    };
    let (Some(sink), Ok(bytes)) = (
        sink,
        base64::engine::general_purpose::STANDARD.decode(&blob),
    ) else {
        return ResourceContent {
            uri: item.uri,
            mime_type: item.mime_type,
            text: Some("Binary content could not be saved to disk: no storage".into()),
            blob_saved_to: None,
        };
    };
    let persist_id = format!(
        "mcp-resource-{}-{index}-{}",
        timestamp_millis(),
        random_suffix()
    );
    match sink
        .persist(bytes, item.mime_type.as_deref(), &persist_id)
        .await
    {
        Ok(path) => ResourceContent {
            uri: item.uri.clone(),
            mime_type: item.mime_type,
            blob_saved_to: Some(path.to_string_lossy().into_owned()),
            text: Some(format!(
                "[Resource from {server} at {requested_uri}] Binary content saved to: {}",
                path.display()
            )),
        },
        Err(error) => ResourceContent {
            uri: item.uri,
            mime_type: item.mime_type,
            text: Some(format!(
                "Binary content could not be saved to disk: {error}"
            )),
            blob_saved_to: None,
        },
    }
}

fn timestamp_millis() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis())
        .unwrap_or_default()
}

/// Six characters, so repeated reads of one URI do not overwrite each other.
fn random_suffix() -> String {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    std::thread::current().id().hash(&mut hasher);
    timestamp_millis().hash(&mut hasher);
    format!("{:x}", hasher.finish())
        .chars()
        .rev()
        .take(6)
        .collect()
}

fn available_names(servers: &[mcp_contracts::McpServerStatus]) -> String {
    if servers.is_empty() {
        return "none".to_owned();
    }
    servers
        .iter()
        .map(|server| server.name.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

/// Map an MCP failure onto the runtime error surface.
fn to_runtime_error(error: McpError) -> ToolRuntimeError {
    match error {
        McpError::NotConnected { server } => ToolRuntimeError::Execution {
            detail: format!("MCP server {server:?} is not connected"),
        },
        McpError::ResourcesUnsupported(server) => ToolRuntimeError::Execution {
            detail: format!("MCP server {server:?} does not support resources"),
        },
        McpError::ResourceNotFound { server, uri } => ToolRuntimeError::Execution {
            detail: format!("MCP server {server:?} has no resource {uri:?}"),
        },
        McpError::ResourceCall { server, uri, .. } => ToolRuntimeError::Execution {
            detail: format!("MCP resource {server:?}/{uri:?} could not be read"),
        },
        McpError::ListFailed(server, _) => ToolRuntimeError::Execution {
            detail: format!("MCP operation on server {server:?} failed"),
        },
        McpError::Unavailable(_) | McpError::Io(_) => ToolRuntimeError::Unavailable,
        _ => ToolRuntimeError::Execution {
            detail: "MCP operation failed".to_owned(),
        },
    }
}

/// Build the registered definition of this tool.
pub fn read_definition(
    service: McpService,
    sink: Option<BlobSink>,
) -> Result<tool_execution_contracts::ToolDefinition, ToolRuntimeError> {
    crate::plugin::definition(
        READ_MCP_RESOURCE_TOOL_NAME,
        describe(),
        input_schema(),
        output_schema(),
        tool_execution_contracts::ToolExecutionMode::Parallel,
        Arc::new(move |arguments: &Value| {
            let service = service.clone();
            let sink = sink.clone();
            let arguments = arguments.clone();
            Box::pin(async move {
                let input = parse(&arguments)?;
                let contents = execute(&service, &input, sink.as_ref()).await?;
                Ok(json!({ "contents": contents }))
            })
        }),
    )
}

#[cfg(test)]
#[path = "../tests/unit/read.rs"]
mod tests;
