//! `ListMcpResourcesTool`: list the resources of the connected MCP servers.
//!
//! Filtering and merging live here; the connection view and the page walk
//! belong to the MCP side. One server that fails contributes an empty list
//! instead of failing the whole call.

use mcp_contracts::{McpServerState, McpService};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::Arc;
use tool_execution_contracts::{ToolName, ToolRuntimeError};

pub const LIST_MCP_RESOURCES_TOOL_NAME: &str = "ListMcpResourcesTool";

/// server filters the listing to one server; omitted means every server.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ListMcpResources {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
}

/// Model-visible description, kept byte-stable for prompt caching.
pub fn describe() -> &'static str {
    "Retrieve available resources from configured MCP servers. \
     Each returned resource carries the standard MCP resource fields plus a 'server' field \
     identifying which server it belongs to.\n\n\
     Parameters:\n\
     - server (optional): the name of a specific MCP server to list resources from. \
     When omitted, resources from every server are returned."
}

pub fn input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "server": {
                "type": "string",
                "description": "Optional server name to filter resources by"
            }
        },
        "additionalProperties": false
    })
}

pub fn output_schema() -> Value {
    json!({
        "type": "array",
        "items": {
            "type": "object",
            "properties": {
                "uri": { "type": "string", "description": "Resource URI" },
                "name": { "type": "string", "description": "Resource name" },
                "mimeType": { "type": "string", "description": "MIME type of the resource" },
                "description": { "type": "string", "description": "Resource description" },
                "server": { "type": "string", "description": "Server that provides this resource" }
            },
            "required": ["uri", "name", "server"],
            "additionalProperties": false
        }
    })
}

#[derive(Debug, thiserror::Error)]
pub enum ListMcpResourcesError {
    #[error("Server {requested:?} not found. Available servers: {available}")]
    ServerNotFound {
        requested: String,
        available: String,
    },
    #[error(transparent)]
    Runtime(#[from] ToolRuntimeError),
}

impl From<ListMcpResourcesError> for ToolRuntimeError {
    fn from(error: ListMcpResourcesError) -> Self {
        match error {
            ListMcpResourcesError::ServerNotFound {
                requested,
                available,
            } => ToolRuntimeError::InvalidInput {
                name: ToolName::new(LIST_MCP_RESOURCES_TOOL_NAME)
                    .expect("LIST_MCP_RESOURCES_TOOL_NAME is a valid tool name"),
                detail: format!("Server {requested:?} not found. Available servers: {available}"),
            },
            ListMcpResourcesError::Runtime(error) => error,
        }
    }
}

fn parse(value: &Value) -> Result<ListMcpResources, ToolRuntimeError> {
    serde_json::from_value(value.clone()).map_err(|error| ToolRuntimeError::InvalidInput {
        name: ToolName::new(LIST_MCP_RESOURCES_TOOL_NAME)
            .expect("LIST_MCP_RESOURCES_TOOL_NAME is a valid tool name"),
        detail: error.to_string(),
    })
}

/// Empty-result text from the reference implementation, not an empty array.
pub const NO_RESOURCES: &str =
    "No resources found. MCP servers may still provide tools even if they have no resources.";

/// List the resources of the selected servers.
///
/// A named server that does not exist is a caller error, because the model can
/// correct the name from the list it gets back. A server that exists but is
/// not connected, or whose fetch fails, yields no entries for that server only.
pub async fn execute(
    service: &McpService,
    input: &ListMcpResources,
) -> Result<Vec<serde_json::Value>, ListMcpResourcesError> {
    let servers = service.servers().await.unwrap_or_default();
    let selected: Vec<_> = match &input.server {
        Some(server) => {
            let matches: Vec<_> = servers.iter().filter(|s| &s.name == server).collect();
            if matches.is_empty() {
                return Err(ListMcpResourcesError::ServerNotFound {
                    requested: server.clone(),
                    available: available_names(&servers),
                });
            }
            matches
        }
        None => servers.iter().collect(),
    };
    let mut listed: Vec<serde_json::Value> = Vec::new();
    for server in selected {
        if server.state != McpServerState::Connected {
            continue;
        }
        match service.list_resources(&server.name).await {
            Ok(resources) => listed.extend(resources.into_iter().map(|resource| {
                let mut item = serde_json::json!({
                    "uri": resource.uri,
                    "name": resource.name,
                    "server": server.name,
                });
                if let Some(mime_type) = resource.mime_type {
                    item["mimeType"] = serde_json::Value::String(mime_type);
                }
                if let Some(description) = resource.description {
                    item["description"] = serde_json::Value::String(description);
                }
                item
            })),
            Err(error) => {
                // One server's failure must not sink the whole result. The
                // error text is left out: it can carry a resource URI.
                let _ = error;
                agent_telemetry::event!(Debug, "MCP resource listing failed");
                tracing::debug!(server = %server.name, "MCP resource listing failed");
            }
        }
    }
    Ok(listed)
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

/// Build the registered definition of this tool.
pub fn list_definition(
    service: McpService,
) -> Result<tool_execution_contracts::ToolDefinition, ToolRuntimeError> {
    crate::plugin::definition(
        LIST_MCP_RESOURCES_TOOL_NAME,
        describe(),
        input_schema(),
        output_schema(),
        tool_execution_contracts::ToolExecutionMode::Parallel,
        Arc::new(move |arguments: &Value| {
            let service = service.clone();
            let arguments = arguments.clone();
            Box::pin(async move {
                let input = parse(&arguments)?;
                let resources = execute(&service, &input)
                    .await
                    .map_err(ToolRuntimeError::from)?;
                if resources.is_empty() {
                    Ok(json!(NO_RESOURCES))
                } else {
                    serde_json::to_value(&resources).map_err(|error| ToolRuntimeError::Execution {
                        detail: error.to_string(),
                    })
                }
            })
        }),
    )
}

#[cfg(test)]
#[path = "../tests/unit/list.rs"]
mod tests;
