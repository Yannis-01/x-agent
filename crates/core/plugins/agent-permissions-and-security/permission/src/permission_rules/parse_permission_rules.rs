//! 解析配置里的规则字符串：`ToolName` 表示整个工具，`ToolName(content)` 表示工具的某类内容。
use crate::contracts::permission::{DecisionVote, PermissionError};
use crate::contracts::permission_rules::*;
use serde_json::json;

/// 内容按文件路径匹配的工具。
pub const FILE_PATH_TOOLS: [&str; 5] = ["Read", "Write", "Edit", "Glob", "Grep"];
/// 内容按命令匹配的工具。
pub const COMMAND_TOOLS: [&str; 2] = ["Bash", "PowerShell"];
/// 文件路径内容匹配器的 ID。
pub const FILE_PATH_MATCHER_ID: &str = "file_path_content";
/// 命令内容匹配器的 ID。
pub const COMMAND_CONTENT_MATCHER_ID: &str = "command_content";
/// 工具级匹配器的 ID。
pub const TOOL_NAME_MATCHER_ID: &str = "tool_name_equals";
/// 虚拟规则名：工作目录外的读取。
pub const EXTERNAL_DIRECTORY_READ: &str = "External_directory_read";
/// 虚拟规则名：工作目录外的写入。
pub const EXTERNAL_DIRECTORY_WRITE: &str = "External_directory_write";
/// 虚拟规则名：写入点文件。
pub const DOTFILE: &str = "Dotfile";

/// 把一条规则字符串解析成规则。解析失败时返回错误，不影响其他规则。
pub fn parse_permission_rule(
    raw: &str,
    behavior: DecisionVote,
    source: PermissionRuleSource,
) -> Result<RuleSpec, crate::contracts::permission::PermissionError> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err(PermissionError::InvalidRequest("empty rule".into()));
    }
    let (tool, content) = match raw.split_once('(') {
        None => (raw, None),
        Some((tool, rest)) => {
            let content = rest.strip_suffix(')').ok_or_else(|| {
                PermissionError::InvalidRequest(format!("unbalanced rule: {raw}"))
            })?;
            (tool.trim(), Some(content.trim()))
        }
    };
    if tool.is_empty() {
        return Err(PermissionError::InvalidRequest(format!(
            "missing tool: {raw}"
        )));
    }
    let id = format!("{source:?}/{raw}");
    let matcher = match content {
        None => RuleSpec {
            id,
            matcher_id: TOOL_NAME_MATCHER_ID.into(),
            behavior,
            parameters: json!({ "name": tool }),
            source,
        },
        Some("") => {
            return Err(PermissionError::InvalidRequest(format!(
                "empty rule content: {raw}"
            )));
        }
        Some(content) if COMMAND_TOOLS.contains(&tool) => RuleSpec {
            id,
            matcher_id: COMMAND_CONTENT_MATCHER_ID.into(),
            behavior,
            parameters: json!({ "tool": tool, "pattern": content }),
            source,
        },
        Some(content) if FILE_PATH_TOOLS.contains(&tool) => RuleSpec {
            id,
            matcher_id: FILE_PATH_MATCHER_ID.into(),
            behavior,
            parameters: json!({ "tool": tool, "pattern": content }),
            source,
        },
        Some(_) => {
            // 其他工具只支持工具级规则，内容级规则无法匹配。
            return Err(PermissionError::InvalidRequest(format!(
                "content rule is not supported for {tool}"
            )));
        }
    };
    Ok(matcher)
}

/// 把规则转换成规则编辑接口使用的规则值：工具名加上可选的规则内容。
/// 只有内置匹配器生成的规则才能转换。
pub fn rule_value_of(
    rule: &RuleSpec,
) -> Option<crate::contracts::permission_rules::PermissionRuleValue> {
    let value = crate::contracts::permission_rules::PermissionRuleValue {
        tool_name: match rule.matcher_id.as_str() {
            TOOL_NAME_MATCHER_ID => rule.parameters.get("name")?.as_str()?.to_owned(),
            COMMAND_CONTENT_MATCHER_ID | FILE_PATH_MATCHER_ID => {
                rule.parameters.get("tool")?.as_str()?.to_owned()
            }
            _ => return None,
        },
        rule_content: match rule.matcher_id.as_str() {
            COMMAND_CONTENT_MATCHER_ID | FILE_PATH_MATCHER_ID => {
                Some(rule.parameters.get("pattern")?.as_str()?.to_owned())
            }
            _ => None,
        },
    };
    Some(value)
}

/// 把规则还原成配置里的原始字符串：`ToolName` 或 `ToolName(content)`。
/// 不是内置匹配器生成的规则返回 None。
pub fn format_permission_rule(rule: &RuleSpec) -> Option<String> {
    match rule.matcher_id.as_str() {
        TOOL_NAME_MATCHER_ID => rule
            .parameters
            .get("name")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned),
        COMMAND_CONTENT_MATCHER_ID | FILE_PATH_MATCHER_ID => {
            let tool = rule.parameters.get("tool")?.as_str()?;
            let pattern = rule.parameters.get("pattern")?.as_str()?;
            Some(format!("{tool}({pattern})"))
        }
        _ => None,
    }
}
