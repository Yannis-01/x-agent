//! 把带 frontmatter 的 Markdown 解析为子代理定义。
//!
//! 解析规则只有这一份：subagent-management 插件从本地目录读取定义文件时使用
//! 它，其他来源（例如插件携带的子代理定义）登记定义时也使用它。文件头由
//! `codeagent-extension-assets` 解析，与技能、命令共用同一套规则；读取文件、发现
//! 定义文件和同名裁决由各来源和目录负责，不在这里。

use codeagent_extension_assets::Frontmatter;
use serde_yaml::Value;
use std::collections::BTreeMap;

use crate::{
    AgentCatalogError, AgentConfig, AgentDefinition, AgentEffort, AgentIsolation, AgentMcpServer,
    AgentMemory, AgentMode, AgentPermissionMode, AgentSource,
};

/// 把一份带 frontmatter 的 Markdown 解析为子代理定义。规则与原来的实现相同。
///
/// 解析只做格式校验，不解释字段的含义。规则来自需求规格：
///
/// * 没有 `name` 的 Markdown 不是子代理定义，静默跳过，当作参考文档；
/// * `name` 存在但不是合法名称、`description` 不是字符串、正文为空时，这份定义
///   无效，调用方记录原因后跳过；
/// * `description` 缺失时回退到 `name`；
/// * 其余字段的取值无效时按未声明处理，不因此拒绝整份定义。
///
/// `label` 用于在名称本身不可用时标识这份定义，通常是文件名去掉扩展名。
/// 返回 `Ok(None)` 表示文件没有声明名称，不是子代理定义。`source` 和 `path`
/// 原样写入定义：前者是登记这份定义的来源，后者是给人看的位置。
pub fn parse_agent_definition(
    frontmatter: &Frontmatter,
    source: AgentSource,
    path: &str,
    label: &str,
) -> Result<Option<AgentDefinition>, AgentCatalogError> {
    parse_definition(frontmatter, source, path, label, false)
}

/// Parse a definition from a compatibility source. Compatibility names may be
/// strings or numbers and are not restricted to lowercase, while native CRUD
/// continues to use the stricter Core filename-safe policy.
pub fn parse_compat_agent_definition(
    frontmatter: &Frontmatter,
    source: AgentSource,
    path: &str,
    label: &str,
) -> Result<Option<AgentDefinition>, AgentCatalogError> {
    parse_definition(frontmatter, source, path, label, true)
}

fn parse_definition(
    frontmatter: &Frontmatter,
    source: AgentSource,
    path: &str,
    label: &str,
    compatibility: bool,
) -> Result<Option<AgentDefinition>, AgentCatalogError> {
    let Some(declared) = frontmatter.values.get("name") else {
        return Ok(None);
    };
    let owned_name;
    let name = match declared {
        Value::String(name) => name.trim(),
        Value::Number(number) if compatibility => {
            owned_name = number.to_string();
            owned_name.as_str()
        }
        _ => return Err(invalid(label, "name must be a string")),
    };
    if name.is_empty() {
        return Err(invalid(label, "name must not be empty"));
    }
    if !compatibility && codeagent_extension_assets::validate_agent_name(name).is_err() {
        return Err(invalid(
            name,
            "name must be 1 to 64 lowercase letters, digits or hyphens",
        ));
    }
    let description = match frontmatter.values.get("description") {
        None | Some(Value::Null) => name.to_owned(),
        Some(Value::String(text)) if !text.trim().is_empty() => text.trim().replace("\\n", "\n"),
        Some(Value::String(_)) => name.to_owned(),
        Some(_) => return Err(invalid(name, "description must be a string")),
    };
    let system_prompt = frontmatter.body.trim();
    if system_prompt.is_empty() {
        return Err(invalid(name, "system prompt is empty"));
    }
    Ok(Some(AgentDefinition {
        name: name.to_owned(),
        description,
        source,
        path: path.to_owned(),
        system_prompt: system_prompt.to_owned(),
        config: Fields(&frontmatter.values).config(),
    }))
}

fn invalid(name: &str, reason: &str) -> AgentCatalogError {
    AgentCatalogError::Invalid(name.to_owned(), reason.to_owned())
}

/// 对一份 frontmatter 的类型化读取。每个读取器对不符合类型的取值返回 `None`，
/// 调用方据此把字段当作未声明。
struct Fields<'a>(&'a BTreeMap<String, Value>);

impl Fields<'_> {
    fn config(&self) -> AgentConfig {
        let (mut tools, denied_by_tools) = self.tools();
        if let Some(tools) = &mut tools {
            normalize_tool_rules(tools);
            deduplicate(tools);
        }
        let mut disallowed_tools = denied_by_tools;
        disallowed_tools.extend(self.string_list("disallowedTools").unwrap_or_default());
        normalize_tool_rules(&mut disallowed_tools);
        deduplicate(&mut disallowed_tools);
        AgentConfig {
            mode: self.one_of("mode", &["subagent", "primary", "all"]).map_or(
                AgentMode::Subagent,
                |value| match value {
                    "primary" => AgentMode::Primary,
                    "all" => AgentMode::All,
                    _ => AgentMode::Subagent,
                },
            ),
            tools,
            disallowed_tools,
            model: self.text("model"),
            effort: self
                .one_of("effort", &["low", "medium", "high", "max", "xhigh"])
                .map(|value| match value {
                    "low" => AgentEffort::Low,
                    "high" => AgentEffort::High,
                    "max" => AgentEffort::Max,
                    "xhigh" => AgentEffort::Xhigh,
                    _ => AgentEffort::Medium,
                })
                .or_else(|| self.positive("effort").map(AgentEffort::Level)),
            max_turns: self.positive("maxTurns"),
            memory: self
                .one_of("memory", &["user", "project", "local"])
                .map(|value| match value {
                    "project" => AgentMemory::Project,
                    "local" => AgentMemory::Local,
                    _ => AgentMemory::User,
                }),
            permission_mode: self
                .one_of(
                    "permissionMode",
                    &[
                        "default",
                        "plan",
                        "acceptEdits",
                        "dontAsk",
                        "bypassPermissions",
                        "auto",
                        // 只在定义里有效的派发语义：继承调用方模式、询问冒泡到父会话。
                        "bubble",
                    ],
                )
                .map(|value| match value {
                    "plan" => AgentPermissionMode::Plan,
                    "acceptEdits" => AgentPermissionMode::AcceptEdits,
                    "dontAsk" => AgentPermissionMode::DontAsk,
                    "bypassPermissions" => AgentPermissionMode::BypassPermissions,
                    "auto" => AgentPermissionMode::Auto,
                    "bubble" => AgentPermissionMode::Bubble,
                    _ => AgentPermissionMode::Default,
                }),
            skills: self.string_list("skills").unwrap_or_default(),
            mcp_servers: self.mcp_servers(),
            hooks: self.mapping("hooks"),
            background: self.flag("background").unwrap_or(false),
            // 目前只有 worktree 一种隔离方式，写了其他取值等于没有声明。
            isolation: self
                .one_of("isolation", &["worktree"])
                .map(|_| AgentIsolation::Worktree),
            color: self.text("color"),
            user_invocable: self.flag("userInvocable").unwrap_or(true),
            initial_prompt: self.text("initialPrompt"),
        }
    }

    /// 非空的字符串值。
    fn text(&self, key: &str) -> Option<String> {
        match self.0.get(key)? {
            Value::String(text) if !text.trim().is_empty() => Some(text.trim().to_owned()),
            _ => None,
        }
    }

    /// 属于 `accepted` 之一的字符串值；其他取值视为未声明。
    fn one_of<'a>(&'a self, key: &str, accepted: &[&str]) -> Option<&'a str> {
        let value = self.0.get(key)?;
        let Value::String(text) = value else {
            return None;
        };
        let text = text.trim();
        accepted.contains(&text).then_some(text)
    }

    /// 布尔值；`true` 和 `false` 都是有效的声明。
    fn flag(&self, key: &str) -> Option<bool> {
        match self.0.get(key)? {
            Value::Bool(flag) => Some(*flag),
            _ => None,
        }
    }

    /// 正整数；`0`、负数和小数都视为未声明。
    fn positive(&self, key: &str) -> Option<u32> {
        match self.0.get(key)? {
            Value::Number(number) => number
                .as_u64()
                .filter(|value| *value > 0)
                .and_then(|value| u32::try_from(value).ok()),
            _ => None,
        }
    }

    /// 字符串（按逗号分隔）或字符串序列。其他取值视为未声明。
    fn string_list(&self, key: &str) -> Option<Vec<String>> {
        match self.0.get(key)? {
            Value::String(text) => Some(
                text.split(',')
                    .map(str::trim)
                    .filter(|item| !item.is_empty())
                    .map(str::to_owned)
                    .collect(),
            ),
            Value::Sequence(items) => Some(
                items
                    .iter()
                    .filter_map(|item| match item {
                        Value::String(text) if !text.trim().is_empty() => {
                            Some(text.trim().to_owned())
                        }
                        _ => None,
                    })
                    .collect(),
            ),
            _ => None,
        }
    }

    /// `tools` 字段：字符串、字符串序列，或者“名称到开关”的映射。映射里取值
    /// 为 `false` 的工具转入禁用列表。其他取值视为未声明。
    ///
    /// 白名单里出现 `"*"` 表示全部工具，与未声明相同：运行时按名称精确匹配
    /// 工具，保留 `"*"` 会让子代理失去全部工具。映射里取值为 `false` 的工具
    /// 仍然转入禁用列表。
    fn tools(&self) -> (Option<Vec<String>>, Vec<String>) {
        match self.0.get("tools") {
            Some(Value::Mapping(mapping)) => {
                let mut allowed = Vec::new();
                let mut denied = Vec::new();
                for (name, enabled) in mapping {
                    let Value::String(name) = name else {
                        continue;
                    };
                    let name = name.trim();
                    if name.is_empty() {
                        continue;
                    }
                    match enabled {
                        Value::Bool(false) => denied.push(name.to_owned()),
                        Value::Bool(true) => allowed.push(name.to_owned()),
                        _ => {}
                    }
                }
                (Self::without_wildcard(allowed), denied)
            }
            _ => (
                self.string_list("tools").and_then(Self::without_wildcard),
                Vec::new(),
            ),
        }
    }

    /// 白名单里出现 `"*"` 时表示不限制工具，返回 `None`。
    fn without_wildcard(allowed: Vec<String>) -> Option<Vec<String>> {
        (!allowed.iter().any(|name| name == "*")).then_some(allowed)
    }

    /// `mcpServers`：序列里的字符串按名称引用，映射是内联定义；顶层映射的
    /// 每一项是一个内联定义，键是服务器名称。其他形式的项被过滤。
    fn mcp_servers(&self) -> Vec<AgentMcpServer> {
        let Some(value) = self.0.get("mcpServers") else {
            return Vec::new();
        };
        let items: Vec<(Option<String>, &Value)> = match value {
            Value::Sequence(items) => items.iter().map(|item| (None, item)).collect(),
            Value::Mapping(mapping) => mapping
                .iter()
                .filter_map(|(name, config)| match name {
                    Value::String(name) => Some((Some(name.clone()), config)),
                    _ => None,
                })
                .collect(),
            _ => return Vec::new(),
        };
        items
            .into_iter()
            .filter_map(|(name, item)| match item {
                Value::String(reference) if name.is_none() => {
                    Some(AgentMcpServer::Named(reference.trim().to_owned()))
                }
                Value::Mapping(_) => {
                    let mut inline: BTreeMap<String, serde_json::Value> = match to_json(item) {
                        serde_json::Value::Object(inline) => inline.into_iter().collect(),
                        _ => return None,
                    };
                    if let Some(name) = name {
                        inline
                            .entry("name".to_owned())
                            .or_insert_with(|| name.into());
                    }
                    Some(AgentMcpServer::Inline(inline))
                }
                _ => None,
            })
            .collect()
    }

    /// 保持原样的映射字段；键必须是字符串。其他取值视为未声明。
    fn mapping(&self, key: &str) -> BTreeMap<String, serde_json::Value> {
        let Some(Value::Mapping(mapping)) = self.0.get(key) else {
            return BTreeMap::new();
        };
        mapping
            .iter()
            .filter_map(|(name, value)| match name {
                Value::String(name) => Some((name.clone(), to_json(value))),
                _ => None,
            })
            .collect()
    }
}

fn deduplicate(values: &mut Vec<String>) {
    let mut seen = std::collections::BTreeSet::new();
    values.retain(|value| seen.insert(value.clone()));
}

fn normalize_tool_rules(values: &mut [String]) {
    for value in values {
        *value = codeagent_extension_assets::normalize_legacy_tool_rule(value);
    }
}

/// 把 YAML 值转成 JSON 值，供 hooks 和内联 MCP 定义原样携带。无法转换的项
/// 成为 `null`。
fn to_json(value: &Value) -> serde_json::Value {
    match value {
        Value::Null => serde_json::Value::Null,
        Value::Bool(flag) => (*flag).into(),
        Value::Number(number) => serde_json::Value::Number(number_as_json(number)),
        Value::String(text) => text.clone().into(),
        Value::Sequence(items) => items.iter().map(to_json).collect(),
        Value::Mapping(mapping) => serde_json::Value::Object(
            mapping
                .iter()
                .filter_map(|(key, value)| match key {
                    Value::String(key) => Some((key.clone(), to_json(value))),
                    _ => None,
                })
                .collect(),
        ),
        Value::Tagged(tagged) => to_json(&tagged.value),
    }
}

fn number_as_json(number: &serde_yaml::Number) -> serde_json::Number {
    if let Some(value) = number.as_u64() {
        value.into()
    } else if let Some(value) = number.as_i64() {
        value.into()
    } else {
        number
            .as_f64()
            .and_then(serde_json::Number::from_f64)
            .unwrap_or_else(|| 0_i32.into())
    }
}

#[cfg(test)]
#[path = "../tests/unit/agent_definition/tests.rs"]
mod tests;
