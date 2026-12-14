//! 准入阶段的合并规则：把本次请求声明的配置合并到实例当前生效的配置上。
//!
//! 规则是「运行期旋钮非空即刷新、实例身份必须一致」：`model`、`tool_policy`、
//! `agent_name`、`agent_type`、`agent_kind`、`system_prompt`、`source`、`extras` 非空就覆盖，
//! 空值表示未声明、沿用当前值；`agent_id` 必须相等，`parent_agent_id` 一旦声明也必须相等。
//! 身份字段的守护不在这里，而是由业务插件注册的准入监听器完成。

use super::*;

/// 把本次请求声明的配置合并到当前生效的配置上；身份冲突返回 `AgentOptionsConflict`。
///
/// 归一化已经去掉字符串首尾空白，这里仍按空白判断「未声明」，避免调用方绕过归一化时
/// 把一串空格当成非空值。
pub(super) fn merge_options(
    current: &AgentOptions,
    requested: &AgentOptions,
) -> Result<AgentOptions, AgentError> {
    if current.agent_id != requested.agent_id {
        return Err(AgentError::AgentOptionsConflict);
    }
    let parent_agent_id = match (&requested.parent_agent_id, &current.parent_agent_id) {
        // 未声明：沿用实例的归属，不让一次普通输入把子代理变成孤儿。
        (None, current) => current.clone(),
        // 实例本来没有父代理，请求声明了一个：收养。
        (Some(requested), None) => Some(requested.clone()),
        (Some(requested), Some(current)) if requested == current => Some(requested.clone()),
        // 改归属等于换身份，必须 dispose 后重建。
        (Some(_), Some(_)) => return Err(AgentError::AgentOptionsConflict),
    };
    Ok(AgentOptions {
        agent_id: current.agent_id.clone(),
        parent_agent_id,
        agent_name: declared(&requested.agent_name, &current.agent_name),
        agent_type: declared(&requested.agent_type, &current.agent_type),
        // 派发形态：未声明时沿用实例当前的形态，声明了才覆盖。
        agent_kind: requested.agent_kind.or(current.agent_kind),
        system_prompt: declared(&requested.system_prompt, &current.system_prompt),
        // 按键合并没有「删除某个键」的表达，因此整体替换；空 map 表示未声明。
        extras: if requested.extras.is_empty() {
            current.extras.clone()
        } else {
            requested.extras.clone()
        },
        presenter: merge_presenter(&current.presenter, &requested.presenter),
        source: declared(&requested.source, &current.source),
    })
}

/// Preserve undeclared presentation fields when a reused instance accepts new input.
fn merge_presenter(
    current: &agent_runtime_contracts::execution_and_scheduling::AgentPresenter,
    requested: &agent_runtime_contracts::execution_and_scheduling::AgentPresenter,
) -> agent_runtime_contracts::execution_and_scheduling::AgentPresenter {
    agent_runtime_contracts::execution_and_scheduling::AgentPresenter {
        tool_policy: requested
            .tool_policy
            .clone()
            .or_else(|| current.tool_policy.clone()),
        model: requested.model.clone().or_else(|| current.model.clone()),
        mcp_servers: requested
            .mcp_servers
            .clone()
            .or_else(|| current.mcp_servers.clone()),
        skills: requested.skills.clone().or_else(|| current.skills.clone()),
        hooks: requested.hooks.clone().or_else(|| current.hooks.clone()),
        effort: requested.effort.clone().or_else(|| current.effort.clone()),
        memory: requested.memory.clone().or_else(|| current.memory.clone()),
        permission_mode: requested
            .permission_mode
            .clone()
            .or_else(|| current.permission_mode.clone()),
        max_turns: requested.max_turns.or(current.max_turns),
        initial_prompt: requested
            .initial_prompt
            .clone()
            .or_else(|| current.initial_prompt.clone()),
    }
}

/// 请求里声明的值非空就采用，否则沿用当前值。
fn declared(requested: &str, current: &str) -> String {
    if requested.trim().is_empty() {
        current.to_owned()
    } else {
        requested.to_owned()
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/v2/runtime/admission.rs"]
mod tests;
