//! 把 `agent` 选中的子代理定义翻译成一次提交的实例配置。
//!
//! `prompt_async` 的 `agent` 是本次会话实例的代理类型：请求到达时按名称到子代理目录取
//! 定义，把定义里运行期能表达的字段写进 [`AgentOptions`]，随后与其它输入一起交给 Runtime
//! 受理。合并口径：
//!
//! - 系统提示：请求没有声明时用定义里的正文（`prompt_async` 目前没有自己的系统提示字段）；
//! - 工具：白名单取交集（两侧都限制时谁也不能放宽），黑名单取并集（任一侧禁止即禁止）。
//!   定义没有声明任何约束时写一份空策略（`allow = None`、`deny` 为空）：实例复用按“非空
//!   即覆盖”合并，用 `None` 表示“未声明”会让上一个代理类型的约束留在这个实例上；
//! - 模型：请求显式给了模型就以请求为准；否则用定义里的模型。`inherit` 与未声明等价，
//!   角色别名交给选模服务按本会话解析，`provider/model` 直接拆分。模型没有“清空”的表达，
//!   定义不声明模型时沿用实例当前值。
//!
//! 定义里的 `mode`、`permissionMode`、`maxTurns`、`background`、`isolation`、`skills`、
//! `mcpServers`、`hooks`、`effort`、`memory`、`initialPrompt` 在运行期
//! 没有对应通道：权限模式属于会话级配置，轮次上限、隔离与后台语义属于子代理派发。这一层
//! 不解释它们，也不假装生效；只把定义里声明过的取值原样收进 [`AgentOptions::presenter`]
//! 呈现快照，供 `agent-runtime/agent.loop_start` 的订阅方自行展示。
//! `mode` 只约束"能不能作为子代理被派发"，不影响它作为主会话代理类型使用。
//!
//! 与 `agent_coordination` 的定义解析有意不共享代码：那边是子代理派发（按深度裁剪工具、
//! 拒绝 `Primary` 定义、把别名失败当成派发失败），这里是主会话受理（不补派发工具、不按
//! `mode` 过滤）。两份规则共用一段代码只会把两种语义缝在一起。

use agent_runtime_contracts::execution_and_scheduling::{
    AgentOptions, AgentPresenter, AgentPresenterEffort, AgentPresenterMcpServer, ModelRef,
    ToolPolicy,
};
use core_contracts::ModelRole;
use model_selection_contracts::services::ModelSelector;
use std::collections::BTreeSet;
use subagent_management_contracts::{AgentConfig, AgentDefinition, AgentEffort, AgentMcpServer};

/// 定义里表示“沿用调用方默认模型”的标记：与未声明等价，不覆盖请求。
const INHERIT_MODEL: &str = "inherit";

/// 定义查询或翻译失败后的固定后果；每一类对应一个固定的 HTTP 语义。
///
/// 变体不带定义文件的内容：详情只由 [`crate::api`] 按固定文案给出，目录给出的原文不向
/// 调用方转述。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DefinitionError {
    /// 目录里没有请求的代理类型。
    UnknownType,
    /// 宿主没有发布定义目录。
    CatalogueNotMounted,
    /// 目录读不出可用定义：损坏、冲突、不支持或暂时不可用。
    CatalogueUnavailable,
    /// 定义里的模型写法无法转成运行期模型：缺接入标识，或者拆分后有空段。
    ModelInvalid,
    /// 定义里的角色别名无法在本宿主解析：没有选模服务、解析失败或结果没有接入标识。
    ModelUnavailable,
}

/// 把一份定义合并进本次提交的实例配置。
///
/// 调用方显式给出的值优先：系统提示只在为空时补入，模型只在未指定时解析。工具名单按模块
/// 文档的口径合并，并且总是写成显式策略，避免实例复用继承上一个代理类型的约束。
pub(crate) fn apply(
    options: &mut AgentOptions,
    session_id: &str,
    definition: &AgentDefinition,
    selector: Option<&ModelSelector>,
) -> Result<(), DefinitionError> {
    if options.system_prompt.trim().is_empty() {
        options.system_prompt = definition.system_prompt.clone();
    }
    // 定义没有声明约束时也要给出空策略：实例复用按“非空即覆盖”合并，`None` 表示未声明，
    // 会把上一个代理类型留在实例上的约束继承过来。
    options.presenter.tool_policy = Some(
        merge_tool_policy(
            options.presenter.tool_policy.take(),
            definition_policy(&definition.config),
        )
        .unwrap_or_default(),
    );
    if options.presenter.model.is_none() {
        options.presenter.model = resolve_model(&definition.config, session_id, selector)?;
    }
    // 定义里的展示字段补进快照；工具策略与模型已经在上面的合并里落位。
    presenter(&mut options.presenter, &definition.config);
    Ok(())
}

/// 合并请求与定义的工具约束；两侧都没有约束时返回 `None`。
///
/// 白名单只要有一侧是 `None`，就取另一侧——那一侧没有声明限制，约束只能来自声明了的一侧。
/// 两侧都是 `Some` 时取交集。空白名单表示“禁用全部工具”，交集后仍然是空：它明确表达了
/// 禁用，不会被另一侧放大。
fn merge_tool_policy(
    request: Option<ToolPolicy>,
    definition: Option<ToolPolicy>,
) -> Option<ToolPolicy> {
    let (request_allow, request_deny) = match request {
        Some(ToolPolicy { allow, deny, .. }) => (allow, deny),
        None => (None, Vec::new()),
    };
    let (definition_allow, definition_deny) = match definition {
        Some(ToolPolicy { allow, deny, .. }) => (allow, deny),
        None => (None, Vec::new()),
    };
    let allow = match (request_allow, definition_allow) {
        (None, None) => None,
        (Some(only), None) | (None, Some(only)) => Some(normalized(only)),
        (Some(left), Some(right)) => Some(intersection(left, right)),
    };
    let deny = normalized(request_deny.into_iter().chain(definition_deny));
    if allow.is_none() && deny.is_empty() {
        return None;
    }
    Some(ToolPolicy {
        allow,
        deny,
        ..ToolPolicy::default()
    })
}

/// 定义声明的工具约束；`tools` 与 `disallowedTools` 都未声明时返回 `None`。
fn definition_policy(config: &AgentConfig) -> Option<ToolPolicy> {
    (config.tools.is_some() || !config.disallowed_tools.is_empty()).then(|| ToolPolicy {
        allow: config.tools.clone(),
        deny: config.disallowed_tools.clone(),
        ..ToolPolicy::default()
    })
}

/// 归一化名单：去首尾空白、丢弃空名、排序去重。
fn normalized(names: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut names: Vec<String> = names
        .into_iter()
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty())
        .collect();
    names.sort();
    names.dedup();
    names
}

/// 两份白名单的交集：两侧都允许的工具才留下。
fn intersection(left: Vec<String>, right: Vec<String>) -> Vec<String> {
    let right: BTreeSet<String> = normalized(right).into_iter().collect();
    normalized(left)
        .into_iter()
        .filter(|name| right.contains(name))
        .collect()
}

/// 把定义声明的模型解析成运行期模型；`Ok(None)` 表示不覆盖。
fn resolve_model(
    config: &AgentConfig,
    session_id: &str,
    selector: Option<&ModelSelector>,
) -> Result<Option<ModelRef>, DefinitionError> {
    let Some(model) = config.model.as_deref() else {
        return Ok(None);
    };
    if model == INHERIT_MODEL {
        return Ok(None);
    }
    let reasoning_effort = config.effort.map(effort_name);
    if let Some(role) = model_role(model) {
        let selector = selector.ok_or(DefinitionError::ModelUnavailable)?;
        let routed = selector
            .resolve_role_for_session(session_id, role)
            .map_err(|_| DefinitionError::ModelUnavailable)?;
        // 运行期要求接入标识非空；选模服务没有给出时无法路由，按不可用处理。
        let provider = routed
            .provider_id
            .ok_or(DefinitionError::ModelUnavailable)?;
        return Ok(Some(ModelRef {
            provider,
            model: routed.model_id,
            reasoning_effort,
            max_tokens: None,
        }));
    }
    let Some((provider, model)) = model.split_once('/') else {
        return Err(DefinitionError::ModelInvalid);
    };
    if provider.is_empty() || model.is_empty() {
        return Err(DefinitionError::ModelInvalid);
    }
    Ok(Some(ModelRef {
        provider: provider.to_owned(),
        model: model.to_owned(),
        reasoning_effort,
        max_tokens: None,
    }))
}

/// 把定义里的模型别名翻译成内置角色；其余取值按具体模型标识处理。
fn model_role(alias: &str) -> Option<ModelRole> {
    match alias {
        "mainModel" => Some(ModelRole::Main),
        "smallModel" => Some(ModelRole::Small),
        "deepModel" => Some(ModelRole::Deep),
        "vlModel" => Some(ModelRole::Vl),
        _ => None,
    }
}

/// 推理强度的字符串取值：命名级别用小写名，数字级别用十进制。
fn effort_name(effort: AgentEffort) -> String {
    match effort {
        AgentEffort::Low => "low".to_owned(),
        AgentEffort::Medium => "medium".to_owned(),
        AgentEffort::High => "high".to_owned(),
        AgentEffort::Max => "max".to_owned(),
        AgentEffort::Xhigh => "xhigh".to_owned(),
        AgentEffort::Level(level) => level.to_string(),
    }
}

/// 把定义里声明过的展示字段补进配置快照；未声明的保持 `None`。
///
/// 工具策略与模型是运行期旋钮，由调用方在合并阶段单独写入，这里不覆盖它们。
fn presenter(snapshot: &mut AgentPresenter, config: &AgentConfig) {
    snapshot.mcp_servers = (!config.mcp_servers.is_empty()).then(|| {
        config
            .mcp_servers
            .iter()
            .map(presenter_mcp_server)
            .collect()
    });
    snapshot.skills = (!config.skills.is_empty()).then(|| config.skills.clone());
    snapshot.hooks = (!config.hooks.is_empty()).then(|| config.hooks.clone());
    snapshot.effort = config.effort.map(presenter_effort);
    snapshot.memory = config.memory.map(|memory| memory.as_str().to_owned());
    snapshot.permission_mode = config.permission_mode.map(|mode| mode.as_str().to_owned());
    snapshot.max_turns = config.max_turns;
    snapshot.initial_prompt = config.initial_prompt.clone();
}

/// 推理强度的呈现取值：命名级别和数字级别保留定义里的形状，不提前统一成字符串。
fn presenter_effort(effort: AgentEffort) -> AgentPresenterEffort {
    match effort {
        AgentEffort::Level(level) => AgentPresenterEffort::Level(level),
        named => AgentPresenterEffort::Name(effort_name(named)),
    }
}

/// 把定义里的一项 MCP 服务器翻译成呈现快照里的同一语义。
fn presenter_mcp_server(server: &AgentMcpServer) -> AgentPresenterMcpServer {
    match server {
        AgentMcpServer::Named(name) => AgentPresenterMcpServer::Named(name.clone()),
        AgentMcpServer::Inline(config) => AgentPresenterMcpServer::Inline(config.clone()),
    }
}

#[cfg(test)]
#[path = "../tests/unit/agent_definition/tests.rs"]
mod tests;
