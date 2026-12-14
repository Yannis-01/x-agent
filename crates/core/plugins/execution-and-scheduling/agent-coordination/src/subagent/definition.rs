//! 定义层：把 `agent_type` 解析成一次派发可用的 [`ResolvedDefinition`]。
//!
//! 定义层只做两件事：选定义、翻译字段。定义的发现、解析与同名裁决全部由
//! `subagent_management` 的目录负责（[`SubagentCatalogService`]）；派发层拿到的
//! [`ResolvedDefinition`] 已经是运行时可用的形状——系统提示、工具策略、模型、权限模式、
//! 隔离方式、轮次上限与后台标志，因此执行层不再回查目录。
//!
//! # 为什么持有目录的克隆副本，而不是 `ServiceRef`
//!
//! [`SubagentCatalogService`] 自身实现了 `Clone`（内部是 `Arc<dyn SubagentCatalogBackend>`），
//! 克隆共享同一个后端，成本只是一次引用计数。持有克隆而不是 `ServiceRef` 有两个理由：
//! 单元测试可以用一个真实的 `SubagentCatalogService` 套在假后端上直接构造定义层，不必先造
//! 一个 Cordis 上下文；协调器只需在装配（`apply`）时经 `ServiceRef::call` 取一次克隆，之后
//! 每次派发都直接调用，不必为一次定义查询再走一遍服务引用。
//!
//! # 兜底与失败
//!
//! `agent_type` 为 `None` 时用内置的 [`general_purpose`]：不查目录，因此同名文件覆盖不了它。
//! 定义名为 `Some` 但目录里没有时**报错**（[`AgentCoordinationError::AgentTypeNotFound`]），
//! 绝不静默换成通用代理——否则一次失败的派发在调用方看来是成功的。
//!
//! 目录错误按“这次查询能不能拿到定义”映射：`NotFound` 是“没有这个类型”，
//! `Invalid`/`Unavailable` 是“目录读不出可用定义”，`Conflict`/`Unsupported` 同样归到
//! [`AgentCoordinationError::CatalogueUnavailable`]——目录自己拒绝这次查询时，定义无法作为
//! 子代理派发，对派发层而言与目录暂时读不出来是同一个结论：拿不到定义。`detail` 取变体自带
//! 的说明，契约保证这些文本不含文件内容。
//!
//! # 字段翻译
//!
//! - 系统提示原样透传（允许为空字符串）；
//! - 工具策略的深度裁剪见 [`tools_for`]（C-3 规则）；
//! - 模型字符串见 [`resolve_model`]：角色别名交给选模服务解析，解析不了显式失败；
//! - 权限模式保留定义侧的 camelCase 名称，会话参数需要 snake_case 时由执行层转换；
//! - `max_turns`、`background`、`isolation` 直接透传。
//!
//! 展示字段（`mcpServers`、`skills`、`hooks`、`effort`、`memory`、`permissionMode`、`maxTurns`、
//! `initialPrompt`）与模型、工具策略一起收进 `presenter`，派发计划只携带这份快照。
//!
//! 目录查询是同步的（文件来源每次重新扫描），定义层不接管线程调度：一次解析只查一个目录，
//! 成本有界，与其它目录消费方保持同一口径。角色别名同样按同步方式向选模服务查询一次。

use std::sync::Arc;

use agent_coordination_contracts::AgentCoordinationError;
use agent_coordination_contracts::subagent::{BoxFuture, CallerContext, IsolationMode};
use agent_runtime_contracts::execution_and_scheduling::{
    AgentPresenter, AgentPresenterEffort, AgentPresenterMcpServer, ModelRef,
};
use agent_runtime_contracts::runtime::ToolPolicy;
use core_contracts::ModelRole;
use model_selection_contracts::services::ModelSelector;
use subagent_management_contracts::{
    AgentCatalogError, AgentConfig, AgentDefinition, AgentEffort, AgentIsolation, AgentMcpServer,
    AgentMode, SubagentCatalogService,
};

/// 内置通用代理的定义名；`agent_type` 未给出时用它。
const GENERAL_PURPOSE_NAME: &str = "general-purpose";

/// 模型取值的继承标记：与「未声明」一样交给宿主默认模型。
const INHERIT_MODEL: &str = "inherit";

/// 内置通用代理的系统提示：一句固定说明，不依赖目录内容。
const GENERAL_PURPOSE_PROMPT: &str =
    "You are a general-purpose subagent. Complete the task you were given and report the result.";

/// 派发工具的注册名；C-3 规则按这个名字判断要不要补进白名单，也按它判断是否已被禁用。
///
/// 与 `crate::tools` 里 `Agent` 工具的注册名必须一致：改这里就要同步改工具模块的 `AGENT_TOOL`，
/// 否则“给子代理补上派发工具”会补一个工具运行时里不存在的名字。
const AGENT_TOOL: &str = "Agent";

/// 一次派发所依据的定义，字段已翻译成运行时直接可用的形状。
///
/// 由定义层产出、派发层放进 [`crate::subagent::types::DispatchPlan`]，执行层不再回查目录。
/// `None` 一律表示“不覆盖”：工具策略不施加限制、模型沿用宿主默认、权限模式回退会话默认
/// 模式（由会话/宿主决定）、不用隔离、不额外限制轮次。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResolvedDefinition {
    /// 解析到的定义名；内置兜底时为 `"general-purpose"`。
    pub definition_name: String,
    /// 定义给出的系统提示；执行层原样使用，不再拼装。
    pub system_prompt: String,
    /// 请求的隔离方式；当前只支持临时 git worktree。
    pub isolation: Option<IsolationMode>,
    /// 是否始终作为后台任务运行。
    pub background: bool,
    /// 定义声明的配置快照：agent.md 的展示字段，加上解析后的模型、工具策略与权限模式。
    ///
    /// 派发层把它原样放进 [`crate::subagent::types::DispatchPlan`]；工具策略与轮次在派发层
    /// 按深度和请求覆盖后写回快照，快照里的值就是这次 Run 实际生效的值。
    pub presenter: AgentPresenter,
}

/// 定义解析端口：把请求里的 `agent_type` 解析成派发可用的定义。
///
/// 对象安全（返回 [`BoxFuture`]），因此派发层与协调器可以只持有
/// `Arc<dyn SubagentDefinition>`。本 crate 的实现是 [`DefinitionLayer`]；定义解析不缓存
/// 结果，每次派发都按当前目录内容重新解析。
pub trait SubagentDefinition: Send + Sync {
    /// 解析派发所用的定义；`None` 走内置通用代理。
    ///
    /// 失败约定：类型不在目录里返回 [`AgentCoordinationError::AgentTypeNotFound`]；目录给出
    /// 不可派发的定义（`Invalid`/`Unavailable`/`Conflict`/`Unsupported`）返回
    /// [`AgentCoordinationError::CatalogueUnavailable`]；`mode` 为
    /// [`AgentMode::Primary`] 的定义返回 [`AgentCoordinationError::AgentModeNotSubagent`]；
    /// 模型别名解析不了返回 [`AgentCoordinationError::UnsupportedModelAlias`]。
    ///
    /// `caller` 目前不参与解析（目录只按名称查定义）；参数保留是为了让派发链路把同一份调用方
    /// 身份一路带下去，将来需要按调用方限定可见定义时不必改这个契约。
    fn resolve_definition<'a>(
        &'a self,
        agent_type: Option<&'a str>,
        caller: &'a CallerContext,
    ) -> BoxFuture<'a, Result<ResolvedDefinition, AgentCoordinationError>>;

    /// 解析调用方显式指定的模型覆盖；语义与定义里的 `model` 一致。
    ///
    /// 选模服务只有本层持有（角色别名要按调用方会话解析），因此覆盖也在这里解析，派发层只拿
    /// 解析好的运行期模型。
    ///
    /// 失败约定：与 [`Self::resolve_definition`] 的模型解析一致——别名解析不了返回
    /// [`AgentCoordinationError::ModelAliasUnresolved`]，`provider/model` 有空段返回
    /// [`AgentCoordinationError::MissingField`]。
    fn resolve_model<'a>(
        &'a self,
        model: &'a str,
        caller: &'a CallerContext,
    ) -> BoxFuture<'a, Result<Option<ModelRef>, AgentCoordinationError>>;
}

/// 基于 `SubagentCatalogService` 的定义层。
///
/// 持有目录的克隆副本（共享后端），理由见模块文档；克隆定义层共享同一份目录。
#[derive(Clone)]
pub struct DefinitionLayer {
    /// 上游定义目录的克隆副本。
    catalog: SubagentCatalogService,
    /// 选模服务；缺席时角色别名按不可解析失败，不静默换成别的模型。
    selector: Option<Arc<ModelSelector>>,
}

impl DefinitionLayer {
    /// 用给定目录与选模服务构造定义层。
    ///
    /// `selector` 为 `None` 表示宿主没有提供选模服务：具体模型标识照常可用，只有角色别名
    /// 会以 [`AgentCoordinationError::ModelAliasUnresolved`] 显式失败。
    pub fn new(catalog: SubagentCatalogService, selector: Option<Arc<ModelSelector>>) -> Self {
        Self { catalog, selector }
    }
}

impl SubagentDefinition for DefinitionLayer {
    /// 见 [`SubagentDefinition::resolve_definition`]。
    fn resolve_definition<'a>(
        &'a self,
        agent_type: Option<&'a str>,
        caller: &'a CallerContext,
    ) -> BoxFuture<'a, Result<ResolvedDefinition, AgentCoordinationError>> {
        Box::pin(async move {
            let Some(agent_type) = agent_type else {
                return Ok(general_purpose());
            };
            let definition = self.catalog.get(agent_type).map_err(|error| match error {
                AgentCatalogError::NotFound(_) => AgentCoordinationError::AgentTypeNotFound {
                    agent_type: agent_type.to_owned(),
                },
                other => AgentCoordinationError::CatalogueUnavailable {
                    detail: catalogue_detail(&other),
                },
            })?;
            if definition.config.mode == AgentMode::Primary {
                return Err(AgentCoordinationError::AgentModeNotSubagent {
                    agent_type: agent_type.to_owned(),
                });
            }
            resolve_fields(definition, caller, self.selector.as_deref())
        })
    }

    /// 见 [`SubagentDefinition::resolve_model`]。
    fn resolve_model<'a>(
        &'a self,
        model: &'a str,
        caller: &'a CallerContext,
    ) -> BoxFuture<'a, Result<Option<ModelRef>, AgentCoordinationError>> {
        Box::pin(async move { resolve_model(Some(model), None, caller, self.selector.as_deref()) })
    }
}

/// 内置通用代理的兜底定义：`agent_type` 未给出时使用，不查目录。
///
/// 定义名固定为 `general-purpose`，系统提示固定为上面那份内置说明；工具、模型、权限模式、
/// 隔离与轮次上限都不覆盖，后台标志为 `false`（同步派发）。
pub fn general_purpose() -> ResolvedDefinition {
    ResolvedDefinition {
        definition_name: GENERAL_PURPOSE_NAME.to_owned(),
        system_prompt: GENERAL_PURPOSE_PROMPT.to_owned(),
        isolation: None,
        background: false,
        presenter: AgentPresenter::default(),
    }
}

/// 把定义里的 model 字符串解析成运行期模型引用（[`ModelRef`]）。
///
/// 规则按顺序：
/// 1. `None` → `None`（未声明，沿用宿主默认）；
/// 2. `"inherit"` → `None`（继承父级，等价于不提交模型目标）；
/// 3. 角色别名（`smallModel`/`mainModel`/`deepModel`/`vlModel`）→ 交给模型选择服务按调用方
///    会话解析；选择服务缺席或解析失败时以 [`AgentCoordinationError::ModelAliasUnresolved`]
///    显式失败，不静默换成别的模型；
/// 4. 含 `/` → 只切一次，两段都必须非空，否则
///    [`AgentCoordinationError::MissingField`]（`field` 为 `"model"`）；
/// 5. 其余（裸模型标识）→ 只声明模型名、省略接入标识，由模型接入层在调用作用域内
///    按模型标识解析。
///
/// 推理强度来自定义里的 `effort`：它与模型一起构成运行期请求旋钮，必须随模型引用一起下传，
/// 否则继承型 fork 拿不到父会话的思考配置。单次输出上限（`max_tokens`）不在这里声明，由模型
/// 接入层的默认值决定。
pub fn resolve_model(
    model: Option<&str>,
    effort: Option<AgentEffort>,
    caller: &CallerContext,
    selector: Option<&ModelSelector>,
) -> Result<Option<ModelRef>, AgentCoordinationError> {
    let reasoning_effort = effort.map(|effort| effort.to_string());
    let Some(model) = model else {
        // 未声明模型：不提交模型目标，推理强度因此也没有承载者。
        return Ok(None);
    };
    if model == INHERIT_MODEL {
        return Ok(None);
    }
    if let Some(role) = model_role(model) {
        let selector = selector
            .ok_or_else(|| alias_unresolved(model, "the model selection service is unavailable"))?;
        let routed = selector
            .resolve_role_for_session(caller.session_id.as_str(), role)
            .map_err(|error| alias_unresolved(model, &error.to_string()))?;
        // 选模服务给的是模型域路由标识：接入标识可为空，空串表示只声明模型名。
        return Ok(Some(ModelRef {
            provider: routed.provider_id.unwrap_or_default(),
            model: routed.model_id,
            reasoning_effort,
            max_tokens: None,
        }));
    }
    if let Some((provider, model_id)) = model.split_once('/') {
        if provider.is_empty() || model_id.is_empty() {
            return Err(AgentCoordinationError::MissingField {
                field: "model".to_owned(),
            });
        }
        return Ok(Some(ModelRef {
            provider: provider.to_owned(),
            model: model_id.to_owned(),
            reasoning_effort,
            max_tokens: None,
        }));
    }
    // 裸模型标识：省略接入，由模型接入层按模型标识解析。
    Ok(Some(ModelRef {
        provider: String::new(),
        model: model.to_owned(),
        reasoning_effort,
        max_tokens: None,
    }))
}

/// 把协同层使用的模型别名翻译成内置角色；其余取值由调用方决定失败语义。
fn model_role(alias: &str) -> Option<ModelRole> {
    match alias {
        "mainModel" => Some(ModelRole::Main),
        "smallModel" => Some(ModelRole::Small),
        "deepModel" => Some(ModelRole::Deep),
        "vlModel" => Some(ModelRole::Vl),
        _ => None,
    }
}

/// 别名解析失败的固定错误：别名原文与选模服务给出的原因原样保留。
fn alias_unresolved(alias: &str, detail: &str) -> AgentCoordinationError {
    AgentCoordinationError::ModelAliasUnresolved {
        alias: alias.to_owned(),
        detail: detail.to_owned(),
    }
}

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
fn catalogue_detail(error: &AgentCatalogError) -> String {
    match error {
        AgentCatalogError::NotFound(name) => format!("subagent {name} was not found"),
        AgentCatalogError::Invalid(_, reason) => reason.clone(),
        AgentCatalogError::Conflict(name) => format!("subagent {name} already exists"),
        AgentCatalogError::Unsupported(reason) => reason.clone(),
        AgentCatalogError::Unavailable(reason) => reason.clone(),
    }
}

/// 把一份目录定义翻译成 [`ResolvedDefinition`]，失败只来自模型解析。
fn resolve_fields(
    definition: AgentDefinition,
    caller: &CallerContext,
    selector: Option<&ModelSelector>,
) -> Result<ResolvedDefinition, AgentCoordinationError> {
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
        permission_mode: config.permission_mode.map(|mode| mode.as_str().to_owned()),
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

#[cfg(test)]
#[path = "../../tests/unit/subagent/definition/tests.rs"]
mod tests;
