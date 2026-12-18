//! `RefreshMcpTools`: re-read the tool list of the connected MCP servers.
//!
//! The refresh walks the servers one after another. Each entry reports what
//! changed for that server, so the model can see additions and removals
//! without a second call. A server that fails keeps its previous tools and is
//! reported as an error; the other servers are unaffected.

use mcp_contracts::{McpServerState, McpService, McpToolInfo};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::Arc;
use tool_execution_contracts::{ToolName, ToolRuntimeError};

pub const REFRESH_MCP_TOOLS_TOOL_NAME: &str = "RefreshMcpTools";

/// `server` limits the refresh to one server; omitted means every server.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RefreshMcpTools {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
}

/// Model-visible description, kept byte-stable for prompt caching.
pub fn describe() -> &'static str {
    "Refresh the available tools from configured MCP servers. \
     This invalidates the cached MCP tools/list result, re-queries connected servers, \
     and updates the current session's MCP tool registry.\n\n\
     Parameters:\n\
     - server (optional): the name of a specific MCP server to refresh. \
     When omitted, tools from every known MCP server are refreshed."
}

pub fn input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "server": {
                "type": "string",
                "description": "Optional server name to refresh; omitted refreshes every server"
            }
        },
        "additionalProperties": false
    })
}

pub fn output_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "servers": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "server": { "type": "string", "description": "Server that was refreshed" },
                        "status": {
                            "type": "string",
                            "enum": ["refreshed", "not_connected", "error"],
                            "description": "Outcome of the refresh"
                        },
                        "currentToolCount": {
                            "type": "integer",
                            "description": "Number of tools the server advertises after the refresh"
                        },
                        "added": {
                            "type": "array",
                            "items": { "type": "string" },
                            "description": "Tool names that appeared since the previous refresh"
                        },
                        "removed": {
                            "type": "array",
                            "items": { "type": "string" },
                            "description": "Tool names that disappeared since the previous refresh"
                        },
                        "error": { "type": "string", "description": "Failure detail when status is error" }
                    },
                    "required": ["server", "status", "currentToolCount", "added", "removed"],
                    "additionalProperties": false
                }
            }
        },
        "required": ["servers"],
        "additionalProperties": false
    })
}

#[derive(Debug, thiserror::Error)]
pub enum RefreshMcpToolsError {
    #[error("Server {requested:?} not found. Available servers: {available}")]
    ServerNotFound {
        requested: String,
        available: String,
    },
    #[error(transparent)]
    Runtime(#[from] ToolRuntimeError),
}

impl From<RefreshMcpToolsError> for ToolRuntimeError {
    fn from(error: RefreshMcpToolsError) -> Self {
        match error {
            RefreshMcpToolsError::ServerNotFound {
                requested,
                available,
            } => ToolRuntimeError::InvalidInput {
                name: ToolName::new(REFRESH_MCP_TOOLS_TOOL_NAME)
                    .expect("REFRESH_MCP_TOOLS_TOOL_NAME is a valid tool name"),
                detail: format!("Server {requested:?} not found. Available servers: {available}"),
            },
            RefreshMcpToolsError::Runtime(error) => error,
        }
    }
}

fn parse(value: &Value) -> Result<RefreshMcpTools, ToolRuntimeError> {
    serde_json::from_value(value.clone()).map_err(|error| ToolRuntimeError::InvalidInput {
        name: ToolName::new(REFRESH_MCP_TOOLS_TOOL_NAME)
            .expect("REFRESH_MCP_TOOLS_TOOL_NAME is a valid tool name"),
        detail: error.to_string(),
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefreshStatus {
    Refreshed,
    NotConnected,
    Error,
}

/// One server's outcome.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefreshEntry {
    pub server: String,
    pub status: RefreshStatus,
    pub current_tool_count: usize,
    pub added: Vec<String>,
    pub removed: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// The tool names each server advertised at the previous refresh.
///
/// The refresh owns this snapshot: it is the only place that learns both the
/// old and the new list of one server. A server seen for the first time has no
/// previous list, so everything it advertises counts as added.
#[derive(Clone, Debug, Default)]
pub struct ToolSnapshot(
    std::sync::Arc<std::sync::Mutex<std::collections::BTreeMap<String, Vec<String>>>>,
);

impl ToolSnapshot {
    fn previous(&self, server: &str) -> Vec<String> {
        self.0
            .lock()
            .expect("tool snapshot lock")
            .get(server)
            .cloned()
            .unwrap_or_default()
    }

    fn record(&self, server: &str, current: &[String]) {
        self.0
            .lock()
            .expect("tool snapshot lock")
            .insert(server.to_owned(), current.to_vec());
    }
}

/// Refresh the selected servers.
pub async fn execute(
    service: &McpService,
    input: &RefreshMcpTools,
    snapshot: &ToolSnapshot,
) -> Result<Vec<RefreshEntry>, RefreshMcpToolsError> {
    let servers = service.servers().await.unwrap_or_default();
    let selected: Vec<_> = match &input.server {
        Some(server) => {
            let matches: Vec<_> = servers.iter().filter(|s| &s.name == server).collect();
            if matches.is_empty() {
                return Err(RefreshMcpToolsError::ServerNotFound {
                    requested: server.clone(),
                    available: available_names(&servers),
                });
            }
            matches
        }
        None => servers.iter().collect(),
    };
    let mut entries = Vec::with_capacity(selected.len());
    for server in selected {
        let before = snapshot.previous(&server.name);
        if server.state != McpServerState::Connected {
            entries.push(RefreshEntry {
                server: server.name.clone(),
                status: RefreshStatus::NotConnected,
                current_tool_count: before.len(),
                added: Vec::new(),
                removed: Vec::new(),
                error: None,
            });
            continue;
        }
        match service.refresh_tools(&server.name).await {
            Ok(tools) => {
                let current = names(&tools);
                snapshot.record(&server.name, &current);
                entries.push(RefreshEntry {
                    server: server.name.clone(),
                    status: RefreshStatus::Refreshed,
                    current_tool_count: current.len(),
                    added: difference(&current, &before),
                    removed: difference(&before, &current),
                    error: None,
                });
            }
            Err(error) => entries.push(RefreshEntry {
                server: server.name.clone(),
                status: RefreshStatus::Error,
                current_tool_count: before.len(),
                added: Vec::new(),
                removed: Vec::new(),
                error: Some(error.to_string()),
            }),
        }
    }
    Ok(entries)
}

fn names(tools: &[McpToolInfo]) -> Vec<String> {
    let mut names: Vec<String> = tools.iter().map(|tool| tool.name.clone()).collect();
    names.sort();
    names.dedup();
    names
}

fn difference(current: &[String], before: &[String]) -> Vec<String> {
    let mut added: Vec<String> = current
        .iter()
        .filter(|name| !before.contains(name))
        .cloned()
        .collect();
    added.sort();
    added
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
///
/// The tool keeps no session tool set of its own, so a diff against the tools
/// the model currently sees is left to the caller. The refresh reports the
/// absolute current list per server; `added` and `removed` stay empty unless
/// the caller supplies a previous snapshot.
pub fn refresh_definition(
    service: McpService,
) -> Result<tool_execution_contracts::ToolDefinition, ToolRuntimeError> {
    refresh_definition_with(service, Arc::new(ToolSnapshot::default()))
}

pub fn refresh_definition_with(
    service: McpService,
    snapshot: Arc<ToolSnapshot>,
) -> Result<tool_execution_contracts::ToolDefinition, ToolRuntimeError> {
    crate::plugin::definition(
        REFRESH_MCP_TOOLS_TOOL_NAME,
        describe(),
        input_schema(),
        output_schema(),
        // Not declared concurrency-safe: the refresh mutates the session tool
        // set, so it runs exclusively.
        tool_execution_contracts::ToolExecutionMode::Exclusive,
        Arc::new(move |arguments: &Value| {
            let service = service.clone();
            let snapshot = Arc::clone(&snapshot);
            let arguments = arguments.clone();
            Box::pin(async move {
                let input = parse(&arguments)?;
                let servers = execute(&service, &input, &snapshot).await?;
                Ok(json!({ "servers": servers }))
            })
        }),
    )
}

#[cfg(test)]
#[path = "../tests/unit/refresh.rs"]
mod tests;
