//! Contracts for the two deferred-discovery tools.

use serde_json::{Value, json};
use std::collections::BTreeMap;

pub const TOOL_SEARCH_NAME: &str = "ToolSearch";
pub const EXECUTE_TOOL_NAME: &str = "ExecuteTool";

pub const TOOL_SEARCH_DESCRIPTION: &str = "Fetch the full schema definitions of deferred tools so they can be called.\n\
    Deferred tools appear by name only. Until they are loaded, a tool cannot be invoked because its parameter schema is unknown. \
    This tool matches a query against the deferred tool list and returns the matched tools' full input schemas; \
    once a tool's schema appears in that result, it can be called through ExecuteTool like any other tool.\n\n\
    Query forms:\n\
    - \"select:Read,Edit,Grep\": fetch these exact tools by name\n\
    - \"discover:github issue\": list relevant tools without loading their schemas\n\
    - \"notebook jupyter\": keyword search, up to max_results best matches\n\
    - \"+slack send\": \"slack\" is required in the name, ranked by the remaining terms\n\n\
    Use this tool when the available tools do not cover the task.";
pub const EXECUTE_TOOL_DESCRIPTION: &str = "Execute a deferred tool by name. This tool accepts a tool_name and a params object, \
    looks the target tool up in the tool registry, and delegates execution to it through the same guard chain as a direct call.\n\n\
    Use this tool after discovering a deferred tool via ToolSearch. The tool_name must match the exact name ToolSearch returned.\n\n\
    Inputs:\n\
    - tool_name: the exact name of the target tool (string)\n\
    - params: the parameters to pass to the target tool (object)\n\n\
    When the tool is not found, an error is returned suggesting ToolSearch. \
    Do not use ExecuteTool to invoke ToolSearch or ExecuteTool itself; call ToolSearch directly so its discovery results take effect.";
pub const EXECUTE_TOOL_SEARCH_HINT: &str =
    "execute run invoke call a deferred tool by name with parameters";

pub const DEFAULT_MAX_RESULTS: usize = 5;
pub const MAX_RESULT_SIZE_CHARS: usize = 100_000;

pub fn tool_search_input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "query": {
                "type": "string",
                "description": "A tool name, 'select:<name>', 'discover:<name>', or keywords. Prefix required terms with '+'."
            },
            "max_results": {
                "type": "integer",
                "description": "Maximum number of tools to return. Defaults to 5."
            }
        },
        "required": ["query"]
    })
}

pub fn execute_tool_input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "tool_name": {
                "type": "string",
                "description": "Exact name of a tool returned by ToolSearch."
            },
            "params": {
                "type": "object",
                "description": "Arguments to pass to the target tool."
            }
        },
        "required": ["tool_name", "params"]
    })
}

/// Normalized `ToolSearch` input.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolSearchInput {
    pub query: String,
    pub max_results: usize,
}

impl ToolSearchInput {
    /// `max_results` defaults to 5; zero, negative or malformed values fall back
    /// to the default rather than rejecting the call.
    pub fn parse(arguments: &Value) -> Option<Self> {
        let query = arguments.get("query")?.as_str()?.trim().to_owned();
        let max_results = arguments
            .get("max_results")
            .and_then(Value::as_u64)
            .and_then(|value| usize::try_from(value).ok())
            .filter(|value| *value > 0)
            .unwrap_or(DEFAULT_MAX_RESULTS);
        Some(Self { query, max_results })
    }
}

/// Normalized `ExecuteTool` input.
#[derive(Clone, Debug, PartialEq)]
pub struct ExecuteToolInput {
    pub tool_name: String,
    pub params: Value,
}

impl ExecuteToolInput {
    pub fn parse(arguments: &Value) -> Option<Self> {
        let tool_name = arguments.get("tool_name")?.as_str()?.trim().to_owned();
        let params = arguments.get("params")?.clone();
        if !params.is_object() {
            return None;
        }
        Some(Self { tool_name, params })
    }
}

/// One `ToolSearch` hit.
#[derive(Clone, Debug, PartialEq)]
pub struct DiscoveryHit {
    pub name: String,
    pub description: String,
    pub search_hint: Option<String>,
    pub score: f32,
}

/// `ToolSearch` result, serialized into the tool result body.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolSearchResult {
    pub matches: Vec<String>,
    pub query: String,
    pub total_deferred_tools: usize,
    pub pending_mcp_servers: Option<Vec<String>>,
    pub discovery: Vec<DiscoveryHit>,
    pub schemas: BTreeMap<String, Value>,
}

impl ToolSearchResult {
    pub fn to_value(&self) -> Value {
        let schemas: BTreeMap<String, Value> = self
            .schemas
            .iter()
            .map(|(name, schema)| (name.clone(), schema.clone()))
            .collect();
        json!({
            "matches": self.matches,
            "query": self.query,
            "total_deferred_tools": self.total_deferred_tools,
            "pending_mcp_servers": self.pending_mcp_servers,
            "discovery": self.discovery.iter().map(|hit| json!({
                "name": hit.name,
                "description": hit.description,
                "searchHint": hit.search_hint,
                "score": hit.score,
            })).collect::<Vec<_>>(),
            "schemas": schemas,
        })
    }
}
