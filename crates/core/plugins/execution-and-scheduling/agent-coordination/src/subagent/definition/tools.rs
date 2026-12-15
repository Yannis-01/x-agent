//! 工具策略：按深度与定义声明决定子代理能看到的工具集合（设计 C-3）。
//!
//! 本模块只改白名单，不造白名单：`None` 表示定义没有声明工具约束，运行时默认的工具集本来就
//! 包含派发工具，凭空补一份白名单反而会裁掉默认工具。

use agent_runtime_contracts::runtime::ToolPolicy;
use subagent_management_contracts::AgentCatalogError;

/// 派发工具的注册名；C-3 规则按这个名字判断要不要补进白名单，也按它判断是否已被禁用。
///
/// 与 `crate::tools` 里 `Agent` 工具的注册名必须一致：改这里就要同步改工具模块的 `AGENT_TOOL`，
/// 否则“给子代理补上派发工具”会补一个工具运行时里不存在的名字。
const AGENT_TOOL: &str = "Agent";
/// C-3：按深度与工具名单决定子代理能看到的工具集合。
///
/// 从 `policy` 的副本出发（`None` 视为空策略），以下任一条成立就原样返回、不改写：
/// - `inherit_fork`：继承型子代理沿用父会话的上下文与工具面，不在这里裁剪；
/// - `deny` 里已有 `"Agent"`：定义明确禁止派发，不能被白名单补回来；
/// - `depth >= max_depth`：已经到嵌套上限，补上派发工具只会让子代理有机会撞门控拒绝。
///
/// 其余情况只处理白名单：`allow` 为 `Some` 时补 `"Agent"` 再排序去重；`allow` 为 `None` 时
/// 不动——`None` 表示定义**没有声明**白名单，运行时默认的工具集本来就包含派发工具，凭空造
/// 一份白名单反而会把默认工具裁掉。
pub fn tools_for(
    policy: Option<&ToolPolicy>,
    depth: u32,
    max_depth: u32,
    inherit_fork: bool,
) -> ToolPolicy {
    let mut resolved = policy.cloned().unwrap_or_default();
    if inherit_fork || resolved.deny.iter().any(|tool| tool == AGENT_TOOL) || depth >= max_depth {
        return resolved;
    }
    if let Some(allow) = resolved.allow.as_mut() {
        allow.push(AGENT_TOOL.to_owned());
        allow.sort();
        allow.dedup();
    }
    resolved
}

/// 把目录错误变体自带的说明取出来做 `detail`；`NotFound` 不走这里。
///
/// 每个分支只取上游给出的文本，不读定义文件，也不拼接本机路径。
pub(super) fn catalogue_detail(error: &AgentCatalogError) -> String {
    match error {
        AgentCatalogError::NotFound(name) => format!("subagent {name} was not found"),
        AgentCatalogError::Invalid(_, reason) => reason.clone(),
        AgentCatalogError::Conflict(name) => format!("subagent {name} already exists"),
        AgentCatalogError::Unsupported(reason) => reason.clone(),
        AgentCatalogError::Unavailable(reason) => reason.clone(),
    }
}
