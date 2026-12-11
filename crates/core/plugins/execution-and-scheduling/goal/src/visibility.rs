//! goal 两个工具的可见性：在组装模型请求之前，从工具名单里去掉目标工具（设计 8.2 节）。
//!
//! 两个目标工具注册在根作用域，对所有会话可见。子代理会话里它们不能让模型看到，所以 goal 在
//! `pre/context` 上登记一个 [`mapper_listener`]：它从载荷的工具名单里删掉两个目标工具，再把载荷交给
//! 下一个监听器。它只做删减，所以其他插件对工具名单的修改都保留。
//!
//! # 怎样判断是哪一种会话
//!
//! [`context_management_contracts::context::context::events::PreContextPayload`] 里没有实例信息，能用的
//! 只有 `query_source`。上下文组装时它的取值是 `subagent` 或 `main`，见 [`goal_tools_visible`]。

use context_management_contracts::context::service::context::events::ContextPreContextEvent;
use cordis_plugin_sdk::{Listener, ListenerOptions, PluginRunContext, ResourceError};
use model_access_contracts::inference::ToolSchema;

use crate::goal::tools::{GET_GOAL_TOOL, UPDATE_GOAL_TOOL};

/// 两个目标工具的名字，与 [`GET_GOAL_TOOL`]、[`UPDATE_GOAL_TOOL`] 相同。
pub const GOAL_TOOL_NAMES: [&str; 2] = [GET_GOAL_TOOL, UPDATE_GOAL_TOOL];

/// `query_source` 的这个取值表示子代理会话。
const SUBAGENT_QUERY_SOURCE: &str = "subagent";

/// 在给定 `query_source` 的会话里，两个目标工具是否对模型可见。
///
/// `query_source` 是 `subagent` 时不可见；其余取值都按交互式会话处理，工具可见。
///
/// 无人值守任务的会话按设计也不应该看到目标工具（设计 8.2.1 节）。这类会话现在的 `query_source` 也是
/// `main`，与交互式会话无法区分，所以这里没有处理：在接入无人值守模式时补充。
pub fn goal_tools_visible(query_source: &str) -> bool {
    query_source != SUBAGENT_QUERY_SOURCE
}

/// 返回去掉两个目标工具之后的新名单。
///
/// 不修改入参；名单里其余工具保持原来的顺序。名单里没有目标工具时，返回的名单与入参相同。
pub fn without_goal_tools(tools: &[ToolSchema]) -> Vec<ToolSchema> {
    tools
        .iter()
        .filter(|tool| !GOAL_TOOL_NAMES.contains(&tool.name.as_str()))
        .cloned()
        .collect()
}

/// 挂在 `pre/context` 上的监听器：子代理会话里从载荷的工具名单里去掉两个目标工具。
///
/// 它只改写载荷的工具名单，然后把载荷交给下游，不替任何插件做决策。其余情况下载荷原样交给下游。
pub fn mapper_listener() -> Listener<ContextPreContextEvent> {
    Listener::<ContextPreContextEvent>::mapper(|_, mut payload| async move {
        if !goal_tools_visible(&payload.query_source.0) {
            payload.tools = without_goal_tools(&payload.tools);
        }
        Ok(payload)
    })
}

/// 把 [`mapper_listener`] 登记到插件的运行上下文上。
///
/// 登记失败时返回错误，插件因此不会以不完整的状态激活。监听器由插件代次持有，代次退出时自动撤销。
pub fn mount_visibility(context: &PluginRunContext) -> Result<(), ResourceError> {
    context
        .on(mapper_listener().options(ListenerOptions::global()))
        .map(|_| ())
}
