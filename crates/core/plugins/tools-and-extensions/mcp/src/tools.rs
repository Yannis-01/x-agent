//! 把 MCP 工具登记进工具运行时。
//!
//! 每个工具以 `mcp__<服务器>__<工具>` 的名字登记，模型通过工具运行时调用它，
//! 执行器把调用转回 MCP 服务。服务器的参数定义先投影到工具运行时支持的
//! JSON Schema 子集，不能表达的约束不带入，由服务器自己校验。

use crate::elicitation::InFlightSessions;
use codeagent_plugin_tool_runtime::{ToolPresentation, ToolSessionDiscoveryService};
use mcp_contracts::{McpScope, McpService, McpToolInfo};
use serde_json::{Map, Value};
use std::collections::BTreeSet;
use std::sync::Arc;
use tool_execution_contracts::{
    ScopeKey, ToolBodyOutput, ToolCatalog, ToolDefinition, ToolEffect, ToolExecution,
    ToolExecutionMode, ToolName, ToolRawOutput, ToolRegistration, ToolRegistrationOptions,
    ToolRegistrationOwner, ToolResult, ToolRuntimeError, ToolRuntimeService, ToolSourceId,
};

/// 模型看到的工具名的长度上限。
const TOOL_NAME_MAX_LENGTH: usize = 64;
/// 工具说明的长度上限，超出部分被截断。
const DESCRIPTION_MAX_CHARS: usize = 2_000;
/// 参数定义投影的最大嵌套层数，更深的部分不再约束。
const SCHEMA_MAX_DEPTH: usize = 16;
/// 工具运行时接受的类型名。
const SCALAR_AND_COMPLEX_TYPES: [&str; 7] = [
    "object", "array", "string", "number", "integer", "boolean", "null",
];

/// 一台服务器的工具在工具运行时里的登记。释放时自动注销。
pub(crate) struct ToolSet {
    runtime: Arc<ToolRuntimeService>,
    registrations: Vec<ToolRegistration>,
}

impl Drop for ToolSet {
    fn drop(&mut self) {
        for registration in &self.registrations {
            if let Err(error) = self.runtime.unregister(registration) {
                agent_telemetry::event!(Warn, "an MCP tool could not be unregistered");
                tracing::warn!(error = %error, "an MCP tool could not be unregistered");
            }
        }
    }
}

/// 模型看到的工具名。不超过长度上限时是 `mcp__<服务器>__<工具>`；超过时截断并
/// 附上完整名称的稳定后缀，见 [`hashed_tool_name`]。
#[must_use]
pub(crate) fn model_tool_name(server: &str, tool: &str) -> String {
    let full = format!("mcp__{}__{}", sanitize(server), sanitize(tool));
    if full.len() <= TOOL_NAME_MAX_LENGTH {
        full
    } else {
        compress(&full)
    }
}

/// 同一个工具的另一个名字：截断到上限以内，并附上完整名称的稳定后缀。与
/// [`model_tool_name`] 得到的名字不同，用来在不改变调用对象的前提下避开重名。
#[must_use]
pub(crate) fn hashed_tool_name(server: &str, tool: &str) -> String {
    compress(&format!("mcp__{}__{}", sanitize(server), sanitize(tool)))
}

fn compress(full: &str) -> String {
    const SUFFIX_LENGTH: usize = 9;
    let budget = TOOL_NAME_MAX_LENGTH - SUFFIX_LENGTH;
    let mut end = budget;
    while !full.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}_{:08x}", &full[..end], stable_hash(full) & 0xffff_ffff)
}

/// 把参数定义投影到工具运行时支持的写法。根节点始终是一个对象。
#[must_use]
pub(crate) fn project_input_schema(schema: &Value) -> Value {
    let mut root = match schema.as_object() {
        Some(fields) => project_fields(fields, Some("object"), 0),
        None => Map::new(),
    };
    root.insert("type".to_owned(), Value::String("object".to_owned()));
    Value::Object(root)
}

fn project(schema: &Value, depth: usize) -> Value {
    if let Some(flag) = schema.as_bool() {
        return Value::Bool(flag);
    }
    let Some(fields) = schema.as_object() else {
        return Value::Bool(true);
    };
    if depth >= SCHEMA_MAX_DEPTH {
        return Value::Bool(true);
    }
    let kind = match fields.get("type") {
        // 没有声明类型的定义仍然可以带枚举等约束。
        None => None,
        Some(Value::String(kind)) if SCALAR_AND_COMPLEX_TYPES.contains(&kind.as_str()) => {
            Some(kind.as_str())
        }
        // 类型写成数组或者不在支持范围内时不声明类型，也不带入其他约束。
        Some(_) => return Value::Bool(true),
    };
    Value::Object(project_fields(fields, kind, depth))
}

fn project_fields(
    fields: &Map<String, Value>,
    kind: Option<&str>,
    depth: usize,
) -> Map<String, Value> {
    let mut out = Map::new();
    if let Some(kind) = kind {
        out.insert("type".to_owned(), Value::String(kind.to_owned()));
    }
    for key in ["$id", "$comment", "title", "description"] {
        if let Some(value) = fields.get(key).filter(|value| value.is_string()) {
            out.insert(key.to_owned(), value.clone());
        }
    }
    if let Some(values) = unique_json(fields.get("enum").and_then(Value::as_array)) {
        out.insert("enum".to_owned(), Value::Array(values));
    }
    let is_object = kind == Some("object");
    if is_object {
        if let Some(properties) = fields.get("properties").and_then(Value::as_object) {
            out.insert(
                "properties".to_owned(),
                Value::Object(
                    properties
                        .iter()
                        .map(|(name, schema)| (name.clone(), project(schema, depth + 1)))
                        .collect(),
                ),
            );
        }
        if let Some(required) = unique_strings(fields.get("required").and_then(Value::as_array)) {
            out.insert("required".to_owned(), Value::Array(required));
        }
        if let Some(additional) = fields.get("additionalProperties") {
            out.insert(
                "additionalProperties".to_owned(),
                project(additional, depth + 1),
            );
        }
    }
    let (lower, upper) = match kind {
        Some("array") => ("minItems", "maxItems"),
        Some("string") => ("minLength", "maxLength"),
        _ => ("", ""),
    };
    if !lower.is_empty() {
        let min = bound(fields, lower);
        let max = bound(fields, upper);
        // 下限大于上限的定义无法在子集里表达，两个约束都不带入。
        if min.unwrap_or(0) <= max.unwrap_or(u64::MAX) {
            if let Some(min) = min {
                out.insert(lower.to_owned(), Value::from(min));
            }
            if let Some(max) = max {
                out.insert(upper.to_owned(), Value::from(max));
            }
        }
    }
    if kind == Some("array")
        && let Some(items) = fields.get("items")
    {
        out.insert("items".to_owned(), project(items, depth + 1));
    }
    out
}

fn bound(fields: &Map<String, Value>, key: &str) -> Option<u64> {
    fields.get(key).and_then(Value::as_u64)
}

fn unique_strings(values: Option<&Vec<Value>>) -> Option<Vec<Value>> {
    let values = values?;
    let mut seen = BTreeSet::new();
    let unique: Vec<Value> = values
        .iter()
        .filter(|value| value.is_string())
        .filter(|value| seen.insert(value.as_str().unwrap_or_default().to_owned()))
        .cloned()
        .collect();
    (!unique.is_empty()).then_some(unique)
}

fn unique_json(values: Option<&Vec<Value>>) -> Option<Vec<Value>> {
    let values = values?;
    let mut seen: Vec<&Value> = Vec::new();
    for value in values {
        if !seen.iter().any(|other| **other == *value) {
            seen.push(value);
        }
    }
    (!seen.is_empty()).then(|| seen.into_iter().cloned().collect())
}

fn sanitize(segment: &str) -> String {
    let cleaned: String = segment
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '_' | '-') {
                character
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() {
        "x".to_owned()
    } else {
        cleaned
    }
}

/// Percent-encode a registration-source segment so `/` cannot split the segment.
fn encode_source_segment(segment: &str) -> String {
    let mut encoded = String::new();
    for byte in segment.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' => {
                encoded.push(*byte as char)
            }
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    encoded
}

/// FNV-1a。只用来给名称加稳定的后缀，不作安全用途。
fn stable_hash(text: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// 登记一台服务器的全部工具。某个工具名与已有工具冲突时改用带后缀的名字；
/// 仍然冲突的工具被跳过，不影响其他工具。
///
/// # Errors
///
/// 工具运行时拒绝登记时返回错误，此时没有留下任何登记。
pub(crate) fn register(
    runtime: Arc<ToolRuntimeService>,
    discovery: Arc<ToolSessionDiscoveryService>,
    scope: &ScopeKey,
    config_scope: &McpScope,
    server: &str,
    tools: &[McpToolInfo],
    service: McpService,
    sessions: Arc<InFlightSessions>,
) -> Result<ToolSet, ToolRuntimeError> {
    let owner = ToolRegistrationOwner::new();
    let mut registrations = Vec::new();
    let mut failed = None;
    for tool in tools {
        let definition = build_definition(server, tool, &service, &sessions)?;
        let source = ToolSourceId::new(format!(
            "mcp/{}/{}/{}",
            config_scope.as_str(),
            encode_source_segment(server),
            encode_source_segment(&tool.name)
        ))?;
        // 登记选项随每次登记一起交给运行时，所以按需重新构造。
        let options = || ToolRegistrationOptions::new(owner.clone(), source.clone());
        match discovery.register(scope, definition, options(), deferrable()) {
            Ok(registration) => registrations.push(registration),
            Err(ToolRuntimeError::Duplicate { .. }) => {
                // 同名工具来自另一台服务器或内置工具：改用带稳定后缀的名字再试一次。
                let definition = build_hashed_definition(server, tool, &service, &sessions)?;
                match discovery.register(scope, definition, options(), deferrable()) {
                    Ok(registration) => registrations.push(registration),
                    Err(ToolRuntimeError::Duplicate { name }) => {
                        agent_telemetry::event!(
                            Warn,
                            "an MCP tool is skipped because its name is taken",
                        );
                        tracing::warn!(%name, "an MCP tool is skipped because its name is taken");
                    }
                    Err(error) => {
                        failed = Some(error);
                        break;
                    }
                }
            }
            Err(error) => {
                failed = Some(error);
                break;
            }
        }
    }
    let set = ToolSet {
        runtime: Arc::clone(&runtime),
        registrations,
    };
    match failed {
        Some(error) => Err(error),
        None => Ok(set),
    }
}

/// MCP 工具一律声明为可延迟。是否延迟由工具运行时在每次清单查询时决定，
/// MCP 插件不读取任何延迟模式。
fn deferrable() -> ToolPresentation {
    ToolPresentation {
        search_hint: None,
        defer_loading: true,
    }
}

fn build_definition(
    server: &str,
    tool: &McpToolInfo,
    service: &McpService,
    sessions: &Arc<InFlightSessions>,
) -> Result<ToolDefinition, ToolRuntimeError> {
    define(
        &model_tool_name(server, &tool.name),
        tool,
        server,
        service,
        sessions,
    )
}

fn build_hashed_definition(
    server: &str,
    tool: &McpToolInfo,
    service: &McpService,
    sessions: &Arc<InFlightSessions>,
) -> Result<ToolDefinition, ToolRuntimeError> {
    let name = hashed_tool_name(server, &tool.name);
    define(&name, tool, server, service, sessions)
}

fn define(
    name: &str,
    tool: &McpToolInfo,
    server: &str,
    service: &McpService,
    sessions: &Arc<InFlightSessions>,
) -> Result<ToolDefinition, ToolRuntimeError> {
    let description = truncate(&tool.description, DESCRIPTION_MAX_CHARS);
    let captured = service.clone();
    let tool_name = tool.name.clone();
    let server = server.to_owned();
    let sessions = Arc::clone(sessions);
    let executor: tool_execution_contracts::ToolExecutor =
        Arc::new(move |execution: ToolExecution| {
            let service = captured.clone();
            let tool_name = tool_name.clone();
            let server = server.clone();
            let sessions = Arc::clone(&sessions);
            Box::pin(async move {
                // 调用期间这台服务器发起的问询，归属于发起这次调用的会话。
                let session = execution
                    .prepared()
                    .context()
                    .access()
                    .caller()
                    .session_id()
                    .clone();
                let _session = sessions.enter(&server, session);
                let arguments = execution.prepared().effective_arguments().clone();
                let output = match crate::receipts::for_execution(
                    &execution,
                    service.call_tool(&server, &tool_name, arguments),
                )
                .await
                {
                    Ok(result) => serde_json::json!({
                        "content": render(&result),
                        "isError": result.is_error,
                    }),
                    Err(error) => {
                        return Err(ToolRuntimeError::Execution {
                            detail: error.to_string(),
                        });
                    }
                };
                Ok(ToolBodyOutput::Produced(ToolRawOutput::new(output)))
            })
        });
    let definition = ToolDefinition::new(
        ToolName::new(name)?,
        description,
        project_input_schema(&tool.input_schema),
        Vec::new(),
        // 只读工具可以与其他工具并行执行。
        tool.read_only.then(|| {
            Arc::new(|_arguments: &Value| Ok(ToolExecutionMode::Parallel))
                as tool_execution_contracts::ToolExecutionModeResolver
        }),
        executor,
        output_descriptor(),
    )?;
    Ok(definition.with_effect(if tool.read_only {
        ToolEffect::ReadOnly
    } else {
        ToolEffect::Mutating
    }))
}

fn output_descriptor() -> tool_execution_contracts::ToolOutputDescriptor {
    Arc::new(|raw: &ToolRawOutput| {
        let value = raw.value();
        let content = value
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let is_error = value
            .get("isError")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        Ok(ToolResult {
            content,
            structured: None,
            truncated: false,
            is_error,
        })
    })
}

/// 把工具结果转成模型可以阅读的文本。
fn render(result: &mcp_contracts::McpToolResult) -> String {
    let mut text = result.text();
    if text.is_empty()
        && let Some(structured) = &result.structured
    {
        text = serde_json::to_string_pretty(structured).unwrap_or_default();
    }
    for content in &result.content {
        let note = match content {
            mcp_contracts::McpContent::Text { .. } => None,
            mcp_contracts::McpContent::Image { mime_type, data } => {
                Some(format!("[image {mime_type}, {} bytes omitted]", data.len()))
            }
            mcp_contracts::McpContent::Audio { mime_type, data } => {
                Some(format!("[audio {mime_type}, {} bytes omitted]", data.len()))
            }
            mcp_contracts::McpContent::Resource { uri, text, .. } => Some(match text {
                Some(text) => format!("[resource {uri}]\n{text}"),
                None => format!("[binary resource {uri} omitted]"),
            }),
            mcp_contracts::McpContent::Other(value) => {
                Some(format!("[content block omitted: {}]", kind_of(value)))
            }
        };
        if let Some(note) = note {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(&note);
        }
    }
    text
}

fn kind_of(value: &Value) -> String {
    value
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_owned()
}

fn truncate(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut cut = text
        .char_indices()
        .nth(max_chars)
        .map_or(text.len(), |(index, _)| index);
    while !text.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}…", &text[..cut])
}

#[cfg(test)]
#[path = "../tests/unit/tools/tests.rs"]
mod tests;
