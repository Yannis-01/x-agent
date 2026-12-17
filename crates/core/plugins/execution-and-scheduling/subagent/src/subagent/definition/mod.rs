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
//! 定义名为 `Some` 但目录里没有时**报错**（[`SubagentError::AgentTypeNotFound`]），
//! 绝不静默换成通用代理——否则一次失败的派发在调用方看来是成功的。
//!
//! 目录错误按“这次查询能不能拿到定义”映射：`NotFound` 是“没有这个类型”，
//! `Invalid`/`Unavailable` 是“目录读不出可用定义”，`Conflict`/`Unsupported` 同样归到
//! [`SubagentError::CatalogueUnavailable`]——目录自己拒绝这次查询时，定义无法作为
//! 子代理派发，对派发层而言与目录暂时读不出来是同一个结论：拿不到定义。`detail` 取变体自带
//! 的说明，契约保证这些文本不含文件内容。
//!
//! # 字段翻译
//!
//! - 系统提示原样透传（允许为空字符串）；
//! - 工具策略的深度裁剪见 [`tools_for`]（C-3 规则）；
//! - 模型字符串见 [`resolve_model`]：角色别名交给选模服务解析，解析不了显式失败；
//! - 权限模式保留定义侧的 camelCase 名称，会话参数需要 snake_case 时由执行层转换；
//! - `permissionMode: bubble` 不是会话权限模式：它只置位 [`ResolvedDefinition::bubbles_asks`]，
//!   呈现快照里的模式留空，于是走"继承调用方当前模式"那条分支；
//! - `max_turns`、`background`、`isolation` 直接透传。
//!
//! 展示字段（`mcpServers`、`skills`、`hooks`、`effort`、`memory`、`permissionMode`、`maxTurns`、
//! `initialPrompt`）与模型、工具策略一起收进 `presenter`，派发计划只携带这份快照。
//!
//! 目录查询是同步的（文件来源每次重新扫描），定义层不接管线程调度：一次解析只查一个目录，
//! 成本有界，与其它目录消费方保持同一口径。角色别名同样按同步方式向选模服务查询一次。
//!
//! # 文件
//!
//! - [`model`]：模型字符串与角色别名 → `ModelRef`（含推理强度）；
//! - [`tools`]：C-3 深度裁剪与工具白名单；
//! - [`presenter`]：定义 → 配置快照（工具策略、模型与展示字段）。

pub mod model;
pub mod presenter;
pub mod tools;

pub use model::resolve_model;
pub use tools::tools_for;

use std::sync::Arc;

use self::presenter::resolve_fields;
use self::tools::catalogue_detail;
use agent_runtime_contracts::execution_and_scheduling::{AgentPresenter, ModelRef};
use model_selection_contracts::services::ModelSelector;
use subagent_contracts::SubagentError;
use subagent_contracts::subagent::{BoxFuture, CallerContext, IsolationMode};
use subagent_management_contracts::{AgentCatalogError, AgentMode, SubagentCatalogService};

/// 内置通用代理的定义名；`agent_type` 未给出时用它。
const GENERAL_PURPOSE_NAME: &str = "general-purpose";

/// 内置通用代理的系统提示：一句固定说明，不依赖目录内容。
const GENERAL_PURPOSE_PROMPT: &str =
    "You are a general-purpose subagent. Complete the task you were given and report the result.";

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
    /// 定义是否声明了 `permissionMode: bubble`：这条定义的派发沿用调用方会话的权限模式，
    /// 它提出的询问冒泡到父会话，不按"无人值守"改写为拒绝。
    ///
    /// 声明 bubble 时 `presenter.permission_mode` 为 `None`（bubble 不是会话权限模式），
    /// 计划因此走"未声明即继承调用方当前模式"那条分支。
    pub bubbles_asks: bool,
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
    /// 失败约定：类型不在目录里返回 [`SubagentError::AgentTypeNotFound`]；目录给出
    /// 不可派发的定义（`Invalid`/`Unavailable`/`Conflict`/`Unsupported`）返回
    /// [`SubagentError::CatalogueUnavailable`]；`mode` 为
    /// [`AgentMode::Primary`] 的定义返回 [`SubagentError::AgentModeNotSubagent`]；
    /// 模型别名解析不了返回 [`SubagentError::ModelAliasUnresolved`]。
    ///
    /// `caller` 目前不参与解析（目录只按名称查定义）；参数保留是为了让派发链路把同一份调用方
    /// 身份一路带下去，将来需要按调用方限定可见定义时不必改这个契约。
    fn resolve_definition<'a>(
        &'a self,
        agent_type: Option<&'a str>,
        caller: &'a CallerContext,
    ) -> BoxFuture<'a, Result<ResolvedDefinition, SubagentError>>;

    /// 解析调用方显式指定的模型覆盖；语义与定义里的 `model` 一致。
    ///
    /// 选模服务只有本层持有（角色别名要按调用方会话解析），因此覆盖也在这里解析，派发层只拿
    /// 解析好的运行期模型。
    ///
    /// 失败约定：与 [`Self::resolve_definition`] 的模型解析一致——别名解析不了返回
    /// [`SubagentError::ModelAliasUnresolved`]，`provider/model` 有空段返回
    /// [`SubagentError::MissingField`]。
    fn resolve_model<'a>(
        &'a self,
        model: &'a str,
        caller: &'a CallerContext,
    ) -> BoxFuture<'a, Result<Option<ModelRef>, SubagentError>>;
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
    /// 会以 [`SubagentError::ModelAliasUnresolved`] 显式失败。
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
    ) -> BoxFuture<'a, Result<ResolvedDefinition, SubagentError>> {
        Box::pin(async move {
            let Some(agent_type) = agent_type else {
                return Ok(general_purpose());
            };
            let definition = match self.catalog.get(agent_type) {
                Err(AgentCatalogError::NotFound(_)) if agent_type == GENERAL_PURPOSE_NAME => {
                    return Ok(general_purpose());
                }
                other => other,
            }
            .map_err(|error| match error {
                AgentCatalogError::NotFound(_) => SubagentError::AgentTypeNotFound {
                    agent_type: agent_type.to_owned(),
                },
                other => SubagentError::CatalogueUnavailable {
                    detail: catalogue_detail(&other),
                },
            })?;
            if definition.config.mode == AgentMode::Primary {
                return Err(SubagentError::AgentModeNotSubagent {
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
    ) -> BoxFuture<'a, Result<Option<ModelRef>, SubagentError>> {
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
        bubbles_asks: false,
        presenter: AgentPresenter::default(),
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/subagent/definition/tests.rs"]
mod tests;
