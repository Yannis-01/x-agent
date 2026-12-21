//! 决策链：判断一台服务器是否应当连接。
//!
//! 依次是策略过滤、项目审批、启停状态。前一步不通过时不再看后面的步骤。
//! 策略拒绝不能通过启用绕过；停用和等待审批可以由用户显式连接来解决。

use mcp_contracts::{McpError, McpScope, McpServerEntry};
use serde_json::Value;
use std::collections::BTreeSet;

/// 决策使用的设置。
#[derive(Clone, Debug)]
#[non_exhaustive]
pub(crate) struct Policy {
    /// 允许连接的服务器。非空时只有名单内的服务器可以连接。
    pub allowed: BTreeSet<String>,
    /// 禁止连接的服务器，优先于允许名单。
    pub denied: BTreeSet<String>,
    /// Launch-time server denylist, independent of editable settings.
    pub(crate) locked: BTreeSet<String>,
    /// 默认停用的服务器。
    pub disabled: BTreeSet<String>,
    /// 显式启用的服务器，用于配置里声明 `enabled: false` 的条目。
    pub enabled: BTreeSet<String>,
    /// 是否默认批准项目级的服务器。设计规定的缺省值是批准。
    pub approve_all_project: bool,
    /// 已批准在本项目使用的项目级服务器。
    pub approved_project: BTreeSet<String>,
    /// 已拒绝在本项目使用的项目级服务器。
    pub rejected_project: BTreeSet<String>,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            locked: BTreeSet::new(),
            allowed: BTreeSet::new(),
            denied: BTreeSet::new(),
            disabled: BTreeSet::new(),
            enabled: BTreeSet::new(),
            approve_all_project: true,
            approved_project: BTreeSet::new(),
            rejected_project: BTreeSet::new(),
        }
    }
}

impl Policy {
    /// 用一个设置来源的内容更新自己。来源里没有给出的键保持原样，所以调用方按
    ///优先级从低到高依次应用各个来源。
    pub fn apply(&mut self, document: &Value) {
        for (target, key) in [
            (&mut self.denied, "deniedMcpServers"),
            (&mut self.allowed, "allowedMcpServers"),
            (&mut self.disabled, "disabledMcpServers"),
            (&mut self.enabled, "enabledMcpServers"),
            (&mut self.approved_project, "enabledMcpjsonServers"),
            (&mut self.rejected_project, "disabledMcpjsonServers"),
        ] {
            if let Some(values) = strings(document, key) {
                *target = values;
            }
        }
        if let Some(flag) = document
            .get("enableAllProjectMcpServers")
            .and_then(Value::as_bool)
        {
            self.approve_all_project = flag;
        }
    }
}

fn strings(document: &Value, key: &str) -> Option<BTreeSet<String>> {
    document.get(key)?.as_array().map(|items| {
        items
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect()
    })
}

/// 一台服务器的决策结果。
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub(crate) enum Verdict {
    /// 应当连接。
    Connect,
    /// 不连接。用户可以显式连接它来启用。
    Disabled(String),
    /// 来自项目配置，等待用户批准在本项目使用。
    Pending,
    /// 策略拒绝。用户不能通过启用绕过。
    Denied(String),
}

/// 对一台服务器运行决策链。
pub(crate) fn decide(entry: &McpServerEntry, policy: &Policy) -> Verdict {
    if policy.locked.contains(&entry.name) {
        return Verdict::Denied("disabled at launch".into());
    }
    if policy.denied.iter().any(|pattern| matches(pattern, entry)) {
        return Verdict::Denied("denied by the MCP server policy".to_owned());
    }
    if !policy.allowed.is_empty() && !policy.allowed.iter().any(|pattern| matches(pattern, entry)) {
        return Verdict::Denied("not included in the allowed MCP servers".to_owned());
    }
    if entry.scope == McpScope::Project {
        if policy.rejected_project.contains(&entry.name) {
            return Verdict::Disabled("rejected for this project".to_owned());
        }
        let approved = policy.approve_all_project || policy.approved_project.contains(&entry.name);
        if !approved {
            return Verdict::Pending;
        }
    }
    // 配置声明 `enabled: false` 的条目按白名单处理，其余按黑名单处理。
    let disabled = match entry.declared_enabled {
        Some(false) if !policy.enabled.contains(&entry.name) => {
            return Verdict::Disabled(
                "disabled by its configuration; add it to enabledMcpServers".to_owned(),
            );
        }
        Some(false) => false,
        _ => policy.disabled.contains(&entry.name),
    };
    if disabled {
        return Verdict::Disabled("disabled".to_owned());
    }
    Verdict::Connect
}

/// The explicit enable belongs to the server snapshot that was checked.
pub(crate) fn after_enable(
    expected: &McpServerEntry,
    current: Option<McpServerEntry>,
    policy: &Policy,
) -> Result<McpServerEntry, McpError> {
    let current = current.filter(|entry| entry == expected).ok_or_else(|| {
        McpError::Conflict("the MCP configuration changed while enabling the server".to_owned())
    })?;
    if let Verdict::Denied(reason) = decide(&current, policy) {
        return Err(McpError::PermissionDenied(reason));
    }
    Ok(current)
}

/// 策略里的一个条目可以写服务器名、启动命令或端点地址。
fn matches(pattern: &str, entry: &McpServerEntry) -> bool {
    if pattern == entry.name {
        return true;
    }
    let command = match &entry.transport {
        mcp_contracts::McpTransportConfig::Stdio { command, .. } => Some(command.as_str()),
        _ => None,
    };
    pattern == command.unwrap_or_default() || pattern == entry.transport.url().unwrap_or_default()
}

#[cfg(test)]
#[path = "../tests/unit/decision/tests.rs"]
mod tests;
