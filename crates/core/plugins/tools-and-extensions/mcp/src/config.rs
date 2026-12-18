//! 配置条目的解析与合并。
//!
//! 配置文件里的条目按宽松的方式解析：认识的字段进入契约里的类型，取值不合法的
//! 条目被记为无效并说明原因，不影响同一来源里的其他条目。

use mcp_contracts::{McpScope, McpServerEntry, McpToolOverride, McpTransportConfig};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

/// 一个来源里的服务器条目。
#[derive(Clone, Debug)]
pub(crate) struct SourceServers {
    /// 这些条目所在的作用域。
    pub scope: McpScope,
    /// 配置文件的展示路径；运行时登记的来源没有。
    pub config_path: Option<String>,
    /// 服务器名到原始配置对象。
    pub servers: BTreeMap<String, Value>,
}

/// 解析一台服务器的配置得到的字段。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ParsedServer {
    /// 传输参数。
    pub transport: McpTransportConfig,
    /// 对单个工具的覆盖。
    pub tool_overrides: Vec<McpToolOverride>,
    /// 配置里显式声明的 `enabled`。
    pub declared_enabled: Option<bool>,
    /// 单次工具调用允许的时间，单位毫秒。
    pub call_timeout_ms: Option<u64>,
    /// 配置要求 OAuth 认证，却没有给出可以随请求发送的凭据。
    pub needs_auth: bool,
}

/// 合并的结果。
#[derive(Clone, Debug, Default)]
pub(crate) struct MergedConfig {
    /// 同名裁决之后生效的服务器，按名称排序。
    pub servers: BTreeMap<String, McpServerEntry>,
    /// 配置不合法的服务器及其原因。
    pub invalid: BTreeMap<String, InvalidServer>,
}

/// 配置不合法的服务器。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct InvalidServer {
    /// 生效条目所在的作用域。
    pub scope: McpScope,
    /// 配置文件的展示路径。
    pub config_path: Option<String>,
    /// 不合法的原因。
    pub reason: String,
}

/// 解析一台服务器的原始配置对象。
///
/// 常见的 `.mcp.json` 写法不为本地服务器写 `type`：条目里有 `command` 时按 `stdio`
/// 处理。其余条目要用 `type` 说明传输方式。
///
/// # Errors
///
/// 没有 `type` 也没有 `command`、`type` 不是三种传输之一、缺少必需字段或者字段的
/// 类型不对时返回原因。
pub(crate) fn parse_server(value: &Value) -> Result<ParsedServer, String> {
    let fields = value
        .as_object()
        .ok_or_else(|| "the server entry must be an object".to_owned())?;
    let kind = match fields.get("type") {
        None if fields.contains_key("command") => "stdio",
        None => {
            return Err("\"type\" must be one of stdio, http or sse".to_owned());
        }
        Some(Value::String(kind)) => kind.as_str(),
        Some(_) => {
            return Err("\"type\" must be one of stdio, http or sse".to_owned());
        }
    };
    let transport = match kind {
        "stdio" => McpTransportConfig::Stdio {
            command: non_empty_string(fields, "command")?,
            args: string_list(fields, "args")?,
            env: string_map(fields, "env")?,
        },
        "http" => McpTransportConfig::Http {
            url: non_empty_string(fields, "url")?,
            headers: string_map(fields, "headers")?,
        },
        "sse" => McpTransportConfig::Sse {
            url: non_empty_string(fields, "url")?,
            headers: string_map(fields, "headers")?,
        },
        other => {
            return Err(format!(
                "\"type\" must be one of stdio, http or sse, found \"{other}\""
            ));
        }
    };
    let declared_enabled = match fields.get("enabled") {
        None => None,
        Some(Value::Bool(value)) => Some(*value),
        Some(_) => return Err("\"enabled\" must be a boolean".to_owned()),
    };
    let call_timeout_ms =
        match fields.get("timeout") {
            None => None,
            Some(value) => Some(value.as_u64().filter(|millis| *millis > 0).ok_or_else(|| {
                "\"timeout\" must be a positive number of milliseconds".to_owned()
            })?),
        };
    let tool_overrides = tool_overrides(fields)?;
    let needs_auth = matches!(fields.get("oauth"), Some(Value::Object(_)))
        && !headers_contain_credentials(fields);
    Ok(ParsedServer {
        transport,
        tool_overrides,
        declared_enabled,
        call_timeout_ms,
        needs_auth,
    })
}

#[allow(dead_code)]
/// Parse a Claude/OpenCode compatibility entry after converting its transport
/// shape to the native MCP schema. Native `.mcp.json` parsing stays strict.
pub(crate) fn parse_compat_server(value: &Value) -> Result<ParsedServer, String> {
    let mut fields = value
        .as_object()
        .cloned()
        .ok_or_else(|| "the server entry must be an object".to_owned())?;
    if !fields.contains_key("type") {
        if fields.contains_key("command") {
            fields.insert("type".to_owned(), Value::String("stdio".to_owned()));
        } else {
            return Err("\"type\" must be one of stdio, http or sse".to_owned());
        }
    }
    match fields.get("type").and_then(Value::as_str) {
        Some("local") => {
            let command = fields
                .remove("command")
                .ok_or_else(|| "\"command\" is required".to_owned())?;
            let mut command = command
                .as_array()
                .cloned()
                .ok_or_else(|| "\"command\" must be an array of strings".to_owned())?;
            let executable = command
                .first()
                .cloned()
                .filter(Value::is_string)
                .ok_or_else(|| "\"command\" is required".to_owned())?;
            command.remove(0);
            fields.insert("type".to_owned(), Value::String("stdio".to_owned()));
            fields.insert("command".to_owned(), executable);
            fields.insert("args".to_owned(), Value::Array(command));
        }
        Some("remote") => {
            let url = fields
                .get("url")
                .and_then(Value::as_str)
                .ok_or_else(|| "\"url\" is required".to_owned())?;
            fields.insert(
                "type".to_owned(),
                Value::String(codeagent_extension_assets::infer_remote_type(url).to_owned()),
            );
        }
        _ => {}
    }
    if !fields.contains_key("env")
        && let Some(environment) = fields.remove("environment")
    {
        fields.insert("env".to_owned(), expand_compat_values(environment));
    }
    if let Some(environment) = fields.get_mut("env") {
        *environment = expand_compat_values(environment.take());
    }
    parse_server(&Value::Object(fields))
}

fn expand_compat_values(value: Value) -> Value {
    match value {
        Value::Object(entries) => Value::Object(
            entries
                .into_iter()
                .map(|(key, value)| {
                    let value = match value {
                        Value::Object(mut object) if object.len() == 1 => {
                            if let Some(Value::String(name)) = object.remove("env") {
                                Value::String(format!("${{{name}}}"))
                            } else if let Some(Value::String(path)) = object.remove("file") {
                                std::fs::read_to_string(path)
                                    .map(|text| {
                                        Value::String(
                                            text.trim_end_matches(['\r', '\n']).to_owned(),
                                        )
                                    })
                                    .unwrap_or(Value::Null)
                            } else {
                                Value::Object(object)
                            }
                        }
                        value => value,
                    };
                    (key, value)
                })
                .collect(),
        ),
        value => value,
    }
}
fn headers_contain_credentials(fields: &Map<String, Value>) -> bool {
    fields
        .get("headers")
        .and_then(Value::as_object)
        .is_some_and(|headers| {
            headers.keys().any(|name| {
                name.eq_ignore_ascii_case("authorization") || name.eq_ignore_ascii_case("x-api-key")
            })
        })
}

fn non_empty_string(fields: &Map<String, Value>, key: &str) -> Result<String, String> {
    let value = match fields.get(key) {
        None | Some(Value::Null) => return Err(format!("\"{key}\" is required")),
        Some(Value::String(value)) => value,
        Some(_) => return Err(format!("\"{key}\" must be a string")),
    };
    if value.trim().is_empty() {
        Err(format!("\"{key}\" must not be empty"))
    } else {
        Ok(value.clone())
    }
}

fn string_list(fields: &Map<String, Value>, key: &str) -> Result<Vec<String>, String> {
    match fields.get(key) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| {
                item.as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| format!("\"{key}\" must be an array of strings"))
            })
            .collect(),
        Some(_) => Err(format!("\"{key}\" must be an array of strings")),
    }
}

fn string_map(fields: &Map<String, Value>, key: &str) -> Result<BTreeMap<String, String>, String> {
    match fields.get(key) {
        None | Some(Value::Null) => Ok(BTreeMap::new()),
        Some(Value::Object(entries)) => entries
            .iter()
            .map(|(name, value)| match scalar_string(value) {
                Some(text) => Ok((name.clone(), text)),
                None => Err(format!("\"{key}.{name}\" must be a string")),
            })
            .collect(),
        Some(_) => Err(format!("\"{key}\" must be an object")),
    }
}

/// 环境变量和请求头的值允许写成数字或布尔值，使用时按文本处理。
fn scalar_string(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        Value::Bool(flag) => Some(flag.to_string()),
        Value::Object(object) => {
            if let Some(name) = object.get("env").and_then(Value::as_str) {
                return Some(format!("${{{name}}}"));
            }
            object
                .get("file")
                .and_then(Value::as_str)
                .and_then(|path| std::fs::read_to_string(path).ok())
                .map(|text| text.trim_end_matches(['\r', '\n']).to_owned())
        }
        _ => None,
    }
}

fn tool_overrides(fields: &Map<String, Value>) -> Result<Vec<McpToolOverride>, String> {
    match fields.get("tools") {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| {
                let item = item
                    .as_object()
                    .ok_or_else(|| "\"tools\" must be an array of objects".to_owned())?;
                let name = item
                    .get("name")
                    .and_then(Value::as_str)
                    .filter(|name| !name.is_empty())
                    .ok_or_else(|| "every tool override needs a \"name\"".to_owned())?;
                let enabled = match item.get("enabled") {
                    None | Some(Value::Null) => true,
                    Some(Value::Bool(flag)) => *flag,
                    Some(_) => {
                        return Err(format!("\"enabled\" of tool {name} must be a boolean"));
                    }
                };
                let description = match item.get("description") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(text)) => Some(text.clone()),
                    Some(_) => {
                        return Err(format!("\"description\" of tool {name} must be a string"));
                    }
                };
                Ok(McpToolOverride {
                    name: name.to_owned(),
                    enabled,
                    description,
                })
            })
            .collect(),
        Some(_) => Err("\"tools\" must be an array of objects".to_owned()),
    }
}

/// 按优先级合并各个来源。`sources` 从低到高排列，同名时保留靠后的那个。
/// 每个来源里无法解析的条目被记入 [`MergedConfig::invalid`]，不会遮蔽其他来源里
/// 同名的有效条目。
pub(crate) fn merge(sources: &[SourceServers]) -> MergedConfig {
    merge_with(sources, parse_server)
}

#[allow(dead_code)]
pub(crate) fn merge_compat(sources: &[SourceServers]) -> MergedConfig {
    merge_with(sources, parse_compat_server)
}

fn merge_with(
    sources: &[SourceServers],
    parser: fn(&Value) -> Result<ParsedServer, String>,
) -> MergedConfig {
    let mut merged = MergedConfig::default();
    for source in sources {
        for (name, raw) in &source.servers {
            match parser(raw) {
                Ok(parsed) => {
                    merged.servers.insert(
                        name.clone(),
                        McpServerEntry {
                            name: name.clone(),
                            scope: source.scope,
                            transport: parsed.transport,
                            tool_overrides: parsed.tool_overrides,
                            declared_enabled: parsed.declared_enabled,
                            call_timeout_ms: parsed.call_timeout_ms,
                            needs_auth: parsed.needs_auth,
                            config_path: source.config_path.clone(),
                        },
                    );
                    merged.invalid.remove(name);
                }
                Err(reason) => {
                    // 无法解析的条目不遮蔽其他来源里同名的有效条目；只有确实没有
                    // 可用的替代时，才把它报告为配置有误。
                    if !merged.servers.contains_key(name) {
                        merged.invalid.insert(
                            name.clone(),
                            InvalidServer {
                                scope: source.scope,
                                config_path: source.config_path.clone(),
                                reason,
                            },
                        );
                    }
                }
            }
        }
    }
    merged
}

/// 读取 `.mcp.json` 的正文。文件里 `mcpServers` 之外的内容由 [`write_project_file`]
/// 原样保留。
///
/// # Errors
///
/// 正文不是 JSON 对象，或者 `mcpServers` 不是对象时返回原因。
pub(crate) fn parse_project_file(text: &str) -> Result<BTreeMap<String, Value>, String> {
    let root: Value =
        serde_json::from_str(text).map_err(|error| format!("not valid JSON: {error}"))?;
    if !root.is_object() {
        return Err("the project file must contain a JSON object".to_owned());
    }
    let servers = root
        .get("mcpServers")
        .cloned()
        .unwrap_or_else(|| Value::Object(Map::new()));
    let servers = servers
        .as_object()
        .ok_or_else(|| "\"mcpServers\" must be an object".to_owned())?;
    Ok(servers
        .iter()
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect())
}

/// 把服务器写回 `.mcp.json` 的正文。`raw` 为 `None` 时移除这台服务器。
/// 文件里其他顶层内容保持不变。
///
/// # Errors
///
/// `original` 不是 JSON 对象时返回原因。
pub(crate) fn write_project_file(
    original: Option<&str>,
    name: &str,
    raw: Option<&Value>,
) -> Result<String, String> {
    let mut root: Map<String, Value> = match original {
        None => Map::new(),
        Some(text) => serde_json::from_str::<Value>(text)
            .map_err(|error| format!("not valid JSON: {error}"))?
            .as_object()
            .cloned()
            .ok_or_else(|| "the project file must contain a JSON object".to_owned())?,
    };
    let servers = root
        .entry("mcpServers".to_owned())
        .or_insert_with(|| Value::Object(Map::new()));
    let servers = servers
        .as_object_mut()
        .ok_or_else(|| "\"mcpServers\" must be an object".to_owned())?;
    match raw {
        Some(raw) => {
            servers.insert(name.to_owned(), raw.clone());
        }
        None => {
            servers.remove(name);
        }
    }
    let mut text = serde_json::to_string_pretty(&Value::Object(root))
        .map_err(|error| format!("cannot serialise the project file: {error}"))?;
    text.push('\n');
    Ok(text)
}

#[cfg(test)]
#[path = "../tests/unit/config/tests.rs"]
mod tests;
