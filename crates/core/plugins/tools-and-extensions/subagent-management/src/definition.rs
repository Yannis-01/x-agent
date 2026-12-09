//! 把一份带 frontmatter 的 Markdown 解析为子代理定义。
//!
//! 解析规则和实现都在契约 crate 的
//! [`parse_agent_definition`](subagent_management_contracts::parse_agent_definition)
//! 里：其他来源（例如插件携带的子代理定义）登记定义时使用同一个函数，磁盘
//! 格式上的行为因此只有一种。

use codeagent_extension_assets::Frontmatter;
use subagent_management_contracts::{AgentCatalogError, AgentDefinition, AgentSource};

/// 解析一份定义。
///
/// `label` 用于在名称本身不可用时标识这份定义，通常是文件名去掉扩展名。
/// 返回 `Ok(None)` 表示文件没有声明名称，不是子代理定义。
pub(crate) fn parse_definition(
    frontmatter: &Frontmatter,
    source: AgentSource,
    path: &str,
    label: &str,
) -> Result<Option<AgentDefinition>, AgentCatalogError> {
    subagent_management_contracts::parse_agent_definition(frontmatter, source, path, label)
}

#[cfg(test)]
#[path = "../tests/unit/definition/tests.rs"]
mod tests;
