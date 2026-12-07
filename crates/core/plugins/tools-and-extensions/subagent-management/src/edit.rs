//! 定义文件的写入：新建时渲染整份文件，修改时只改写被修改的那一段。
//!
//! 修改不重新序列化整个文件头。用户手写的定义里有注释、自己排版的键顺序和
//! 块标量，重新序列化会把它们丢掉。这里按顶层键定位到被修改的那几行，文件
//! 里其余的内容原样保留。

use codeagent_extension_assets::validate_agent_name;
use std::borrow::Cow;
use subagent_management_contracts::{AgentCatalogError, AgentFields};

pub(crate) fn invalid(name: &str, reason: &str) -> AgentCatalogError {
    AgentCatalogError::Invalid(name.to_owned(), reason.to_owned())
}

/// 一个字段在这次写入里的处置。
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Change<T> {
    /// 请求没有提到这个字段：新建时不写入，修改时保持原样。
    Keep,
    Set(T),
    /// 请求要求清空这个字段：新建时不写入，修改时删除对应的键。
    Clear,
}

/// 校验并整理后的写入内容。
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Changes {
    /// `None` 表示请求没有给出这个字段。
    pub description: Option<String>,
    pub system_prompt: Option<String>,
    pub tools: Change<Vec<String>>,
    pub model: Change<String>,
    pub color: Change<String>,
}

impl Changes {
    /// 请求是否没有提出任何改动。
    pub(crate) fn is_empty(&self) -> bool {
        self.description.is_none()
            && self.system_prompt.is_none()
            && self.tools == Change::Keep
            && self.model == Change::Keep
            && self.color == Change::Keep
    }
}

/// 校验并整理要写入的字段：去掉首尾空白，并区分“保持”“设置”和“清空”。
///
/// 对工具、模型和颜色，空字符串或空列表表示清空。描述和系统提示没有“清空”
/// 的含义，给出空字符串是错误。
pub(crate) fn normalize(name: &str, fields: &AgentFields) -> Result<Changes, AgentCatalogError> {
    let text = |value: &Option<String>, key: &str| match value {
        None => Ok(None),
        // 描述缺失会让定义回退成只显示名称，系统提示缺失会让整份定义无效。
        Some(text) if text.trim().is_empty() => {
            Err(invalid(name, &format!("{key} must not be empty")))
        }
        Some(text) => Ok(Some(text.trim().to_owned())),
    };
    let tools = match &fields.tools {
        None => Change::Keep,
        Some(tools) => {
            let mut names = Vec::new();
            for tool in tools {
                let tool = tool.trim();
                // `*` 表示全部工具，与不声明这个字段相同。
                if tool.is_empty() || tool == "*" {
                    continue;
                }
                if tool.chars().any(char::is_control) {
                    return Err(invalid(name, "tools must be single-line tool names"));
                }
                names.push(tool.to_owned());
            }
            if names.is_empty() {
                Change::Clear
            } else {
                Change::Set(names)
            }
        }
    };
    let optional = |value: &Option<String>| match value.as_deref().map(str::trim) {
        None => Change::Keep,
        Some("") => Change::Clear,
        Some(text) => Change::Set(text.to_owned()),
    };
    Ok(Changes {
        description: text(&fields.description, "description")?,
        system_prompt: text(&fields.system_prompt, "systemPrompt")?,
        tools,
        model: optional(&fields.model),
        color: optional(&fields.color),
    })
}

/// 校验名称。与读取定义时使用同一条规则，写入的文件才能被读回来。
pub(crate) fn validate_name(name: &str) -> Result<(), AgentCatalogError> {
    if validate_agent_name(name).is_err() {
        return Err(invalid(
            name,
            "name must be 1 to 64 lowercase letters, digits or hyphens",
        ));
    }
    Ok(())
}

/// 新建一份定义文件的内容。`Keep` 和 `Clear` 的字段都不写入。
pub(crate) fn render(name: &str, changes: &Changes) -> String {
    let mut yaml = format!("name: {}\n", scalar(name));
    yaml.push_str(&format!(
        "description: {}\n",
        scalar(changes.description.as_deref().unwrap_or_default())
    ));
    if let Change::Set(list) = &changes.tools {
        yaml.push_str(&format!("tools: {}\n", tools(list)));
    }
    for (key, value) in [("model", &changes.model), ("color", &changes.color)] {
        if let Change::Set(value) = value {
            yaml.push_str(&format!("{key}: {}\n", scalar(value)));
        }
    }
    format!(
        "---\n{yaml}---\n{}\n",
        changes.system_prompt.as_deref().unwrap_or_default()
    )
}

/// 在文件头的原文里写入 `changes` 给出的改动，返回新的文件头原文。
///
/// 每个改动替换同名的顶层键；文件头里没有这个键时追加在末尾。`Clear` 删除
/// 对应的键，`Keep` 不动它。没有被提到的键、注释和排版都保持原样。
///
/// 文件头必须使用块格式并含有顶格的 `name` 键，否则无法可靠地定位顶层键，
/// 这时返回 `Invalid`，文件不被改动。
pub(crate) fn edit(name: &str, yaml: &str, changes: &Changes) -> Result<String, AgentCatalogError> {
    let mut lines: Vec<Cow<'_, str>> = split_lines(yaml).map(Cow::Borrowed).collect();
    if top_level_range(&lines, "name").is_none() {
        return Err(invalid(
            name,
            "the frontmatter is not in block layout and cannot be edited",
        ));
    }
    // 新写入的行沿用文件原有的换行符。
    let newline = if yaml.contains("\r\n") { "\r\n" } else { "\n" };
    if let Some(description) = &changes.description {
        set_top_level(
            &mut lines,
            "description",
            Some(scalar(description)),
            newline,
        );
    }
    let tools = match &changes.tools {
        Change::Keep => None,
        Change::Clear => Some(None),
        Change::Set(list) => Some(Some(tools(list))),
    };
    let scalar_change = |change: &Change<String>| match change {
        Change::Keep => None,
        Change::Clear => Some(None),
        Change::Set(value) => Some(Some(scalar(value))),
    };
    let edits = [
        ("tools", tools),
        ("model", scalar_change(&changes.model)),
        ("color", scalar_change(&changes.color)),
    ];
    for (key, value) in edits {
        // `None` 表示不动这个键；`Some(None)` 表示删除它。
        if let Some(value) = value {
            set_top_level(&mut lines, key, value, newline);
        }
    }
    Ok(lines.iter().map(|line| line.as_ref()).collect())
}

/// 把一个字符串写成 YAML 标量，必要时加引号和转义。
fn scalar(text: &str) -> String {
    serde_yaml::to_string(&serde_yaml::Value::String(text.to_owned()))
        .unwrap_or_else(|_| serde_json::to_string(text).expect("a string always serializes"))
        .trim_end_matches(['\r', '\n'])
        .to_owned()
}

/// 工具列表的流式写法，例如 `[Read, Grep]`。它只占一行，后续修改才能继续
/// 按行定位顶层键。
fn tools(tools: &[String]) -> String {
    let items: Vec<_> = tools.iter().map(|tool| scalar(tool)).collect();
    format!("[{}]", items.join(", "))
}

/// 顶层键 `key` 所在的行范围：从键所在的那一行起，到下一个顶格行之前。
/// 嵌套的内容、块标量的正文和空行都属于这个键。
fn top_level_range(lines: &[Cow<'_, str>], key: &str) -> Option<std::ops::Range<usize>> {
    let start = lines.iter().position(|line| is_top_level_key(line, key))?;
    let end = lines[start + 1..]
        .iter()
        .position(|line| line.starts_with(|character: char| !character.is_whitespace()))
        .map_or(lines.len(), |offset| start + 1 + offset);
    Some(start..end)
}

fn is_top_level_key(line: &str, key: &str) -> bool {
    line.strip_prefix(key)
        .is_some_and(|rest| rest.trim_start_matches(' ').starts_with(':'))
}

/// 把顶层键 `key` 换成 `rendered` 那一行；`rendered` 为 `None` 时删除这个键。
/// 文件头里没有这个键时，只在给出新值的情况下追加它。
fn set_top_level(lines: &mut Vec<Cow<'_, str>>, key: &str, value: Option<String>, newline: &str) {
    let rendered = value.map(|value| Cow::Owned(format!("{key}: {value}{newline}")));
    match top_level_range(lines, key) {
        Some(range) => {
            lines.splice(range, rendered);
        }
        None => lines.extend(rendered),
    }
}

/// 按行拆分，每一段保留自己的换行符。
fn split_lines(text: &str) -> impl Iterator<Item = &str> {
    let mut remaining = text;
    std::iter::from_fn(move || {
        if remaining.is_empty() {
            return None;
        }
        let end = remaining
            .find('\n')
            .map_or(remaining.len(), |index| index + 1);
        let (line, rest) = remaining.split_at(end);
        remaining = rest;
        Some(line)
    })
}

#[cfg(test)]
#[path = "../tests/unit/edit/tests.rs"]
mod tests;
