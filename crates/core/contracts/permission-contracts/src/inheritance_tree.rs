//! 询问归属的代理继承树：子代理发起的权限询问按继承树根节点路由到发起会话。
//!
//! Agent Runtime 在准备工具调用时把继承树写进 `CallContext`，工具运行时的 `ToolCallOrigin`
//! 复制该字段；审批插件处理 `tool.execute.ask` 时直接读取，带进 `permission.asked`
//! 的内部事件。SSE 转换层据此把子代理的询问路由到根节点所属会话，而不是子代理自己的会话。

use core_contracts::{AgentId, InheritanceTree};

/// 子代理询问应当路由到的根节点标识。
///
/// 只有当前节点不是整棵树的根（即父标识非空）时才返回根节点：根节点自己发起的询问仍路由到
/// 自己的会话。当前节点缺失（结构异常或旧事件缺字段）时返回 `None`，调用方保持原会话路由。
pub fn subagent_root_agent_id(tree: &InheritanceTree) -> Option<&AgentId> {
    fn current(node: &InheritanceTree) -> Option<&InheritanceTree> {
        if node.is_current {
            Some(node)
        } else {
            node.children.iter().find_map(current)
        }
    }
    let current = current(tree)?;
    (!std::ptr::eq(current, tree)).then_some(&tree.agent_id)
}

#[cfg(test)]
#[path = "../tests/unit/inheritance_tree.rs"]
mod tests;
