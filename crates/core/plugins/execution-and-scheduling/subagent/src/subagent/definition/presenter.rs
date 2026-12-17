//! 展示快照：把一份目录定义翻译成 [`ResolvedDefinition`] 的配置面。
//!
//! 工具策略与模型先取定义声明值；派发层随后把实际生效的策略（深度裁剪、请求覆盖）与轮次写回
//! 快照，执行层不再重新拼装。这里只做形状翻译，不读目录、不判断形态。

use agent_runtime_contracts::execution_and_scheduling::{
    AgentPresenter, AgentPresenterEffort, AgentPresenterMcpServer, ModelRef,
};
use agent_runtime_contracts::runtime::ToolPolicy;
use model_selection_contracts::services::ModelSelector;
use subagent_contracts::SubagentError;
use subagent_contracts::subagent::{CallerContext, IsolationMode};
use subagent_management_contracts::{
    AgentConfig, AgentDefinition, AgentEffort, AgentIsolation, AgentMcpServer, AgentPermissionMode,
};

use super::ResolvedDefinition;
use super::model::resolve_model;
/// 把一份目录定义翻译成 [`ResolvedDefinition`]，失败只来自模型解析。
pub(super) fn resolve_fields(
    definition: AgentDefinition,
    caller: &CallerContext,
    selector: Option<&ModelSelector>,
) -> Result<ResolvedDefinition, SubagentError> {
    let AgentDefinition {
        name,
        system_prompt,
        config,
        ..
    } = definition;
    let model = resolve_model(config.model.as_deref(), config.effort, caller, selector)?;
    Ok(ResolvedDefinition {
        definition_name: name,
        system_prompt,
        isolation: config.isolation.map(isolation_mode),
        background: config.background,
        // bubble 只为派发策略置位；它不是会话权限模式，因此不进呈现快照。
        bubbles_asks: config.permission_mode == Some(AgentPermissionMode::Bubble),
        presenter: definition_presenter(&config, model),
    })
}

/// 按定义组装派发链携带的配置快照。
///
/// 工具策略与模型先取定义声明值；派发层会把实际生效的策略（深度裁剪、请求覆盖）和轮次
/// 写回快照，执行层不再重新拼装。
fn definition_presenter(config: &AgentConfig, model: Option<ModelRef>) -> AgentPresenter {
    AgentPresenter {
        tool_policy: tool_policy(config),
        model,
        mcp_servers: (!config.mcp_servers.is_empty()).then(|| {
            config
                .mcp_servers
                .iter()
                .map(presenter_mcp_server)
                .collect()
        }),
        skills: (!config.skills.is_empty()).then(|| config.skills.clone()),
        hooks: (!config.hooks.is_empty()).then(|| config.hooks.clone()),
        effort: config.effort.map(presenter_effort),
        memory: config.memory.map(|memory| memory.as_str().to_owned()),
        // `bubble` 是派发语义而不是会话权限模式：它留在 `ResolvedDefinition::bubbles_asks` 里，
        // 快照里的模式留空，执行层据此走"继承调用方当前模式"。
        permission_mode: config
            .permission_mode
            .filter(|mode| *mode != AgentPermissionMode::Bubble)
            .map(|mode| mode.as_str().to_owned()),
        max_turns: config.max_turns,
        initial_prompt: config.initial_prompt.clone(),
    }
}

/// 推理强度的呈现取值：命名级别与数字级别保留定义里的形状。
fn presenter_effort(effort: AgentEffort) -> AgentPresenterEffort {
    match effort {
        AgentEffort::Level(level) => AgentPresenterEffort::Level(level),
        named => AgentPresenterEffort::Name(named.to_string()),
    }
}

/// 把定义里的一项 MCP 服务器翻译成呈现快照里的同一语义。
fn presenter_mcp_server(server: &AgentMcpServer) -> AgentPresenterMcpServer {
    match server {
        AgentMcpServer::Named(name) => AgentPresenterMcpServer::Named(name.clone()),
        AgentMcpServer::Inline(config) => AgentPresenterMcpServer::Inline(config.clone()),
    }
}

/// 只在定义声明了工具约束时生成策略：`tools` 是 `Some`（含显式空列表）或排除项非空。
fn tool_policy(config: &AgentConfig) -> Option<ToolPolicy> {
    if config.tools.is_none() && config.disallowed_tools.is_empty() {
        return None;
    }
    Some(ToolPolicy {
        allow: config.tools.clone(),
        deny: config.disallowed_tools.clone(),
        ..ToolPolicy::default()
    })
}

/// 定义侧隔离方式到派发侧隔离方式的映射；两边当前都只有 worktree 一种。
fn isolation_mode(isolation: AgentIsolation) -> IsolationMode {
    match isolation {
        AgentIsolation::Worktree => IsolationMode::Worktree,
    }
}
