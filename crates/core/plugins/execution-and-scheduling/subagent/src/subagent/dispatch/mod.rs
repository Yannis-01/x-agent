//! 派发层：决定执行形态、算嵌套深度、过门控，产出执行计划。
//!
//! 派发层是派发链路上唯一把「请求」翻译成「执行形态」的地方：上层给定义与请求，执行层
//! 只读 [`DispatchPlan`]，不再判断形态、也不回查定义目录。
//!
//! # 形态判定顺序（固定）
//!
//! 1. 「想异步」= 定义声明 `background: true`，**或** `run_mode` 是
//!    [`RunMode::Background`]、[`RunMode::Fork`] 之一；
//! 2. 嵌套层（`caller_depth > 0`）想异步 → [`SubagentError::NestedAsyncSubagentNotAllowed`]。
//!    这条**先于**降级与 fork 判定：嵌套层只能同步，请求不会被悄悄降级成同步放行；
//! 3. 静默请求（[`DispatchInput::silent`]）→ 仅异步形态可用：`Fork` → `InheritFork`，
//!    `Background` 或声明 `background: true` 的定义 → `Background`（静默不登记任务，因此既不查
//!    后台能力，也不降级）；同步请求（显式 `Sync`，或未声明后台而落成同步）→
//!    [`SubagentError::SilentRequiresAsync`]；
//! 4. [`RunMode::Fork`]：后台不可用 → [`SubagentError::BackgroundUnavailable`]，
//!    否则 [`SubagentForm::InheritFork`]。继承型强制后台，因此**不降级**；
//! 5. 其余「想异步」：后台可用 → [`SubagentForm::Background`]，不可用 → [`SubagentForm::Sync`]
//!    （降级由 `SyncResult.actual_form` 标注）；
//! 6. 其余 → [`SubagentForm::Sync`]。
//!
//! # 静默只收窄落盘，不改变形态
//!
//! [`DispatchInput::silent`] 与 `run_mode` 正交：异步形态（后台、继承型 fork）可以静默执行，静默
//! 本身不是第四种形态。它只决定写不写盘（元数据、派发台账）、登不登记任务、发不发通知、进不进
//! 列表，判定统一收在 [`DispatchPlan::is_silent`]；本层因此只在步骤 3 放行一次，不参与静默的
//! 具体行为。同步形态在父回合内阻塞并把结果直接交给调用方，没有可静默的落盘与任务，请求静默
//! 一律拒绝（[`SubagentError::SilentRequiresAsync`]）。
//!
//! # 调用方显式值优先
//!
//! 计划里的系统提示、工具策略、模型、权限模式、轮次上限、隔离方式与工作目录都按
//! 「`DispatchInput` 显式值 > 定义」组装：定义只在未指定时生效。模型覆盖由协调器先经定义层
//! 解析（角色别名要按调用方会话解析，选模服务只有那里拿得到）；工具策略无论来自哪一侧都要过
//! C-3 深度裁剪，覆盖不能绕过嵌套深度限制。
//!
//! 「后台可用」= 任务运行时可用 **且** 门控没有整体禁用后台。两个条件都在构造派发层时
//! 取快照（[`DispatchLayer::new`]），运行期改环境变量不影响已装配的层。
//!
//! # 门控与槽位
//!
//! `route_and_gate` 的步骤顺序固定：取调用方深度 → 判形态 → `depth = caller_depth + 1` →
//! `gate.reserve` → 铸造 `agent_id` → 登记深度 → 组装计划。形态拒绝与门控拒绝都在
//! `reserve` 之前（或 reserve 内部无副作用地）返回，因此**失败不产生计划、不占用槽位**，
//! 也不创建会话。成功时槽位随 [`PlannedDispatch`] 交给协调器，由协调器在 `execute` 返回后
//! 立即调用 [`GateSlot::release`]：同步形态的返回就是终态，后台/继承型的返回只是受理，运行
//! 仍在继续，所以并发上限统计的是在途 `execute` 调用而不是“在跑的子代理”（裁决 48，见
//! [`crate::subagent`] 的模块文档）。提前丢弃也会由 `Drop` 兜底归还，但那是慢路径。
//!
//! # 为什么 `tool_policy` 总是 `Some`
//!
//! [`tools_for`] 的入参是 `Option<&ToolPolicy>`：定义没有声明工具约束时得到默认空策略。
//! 本层总是把它包成 `Some(..)`，于是执行层永远拿到「显式策略」的两种取值之一，不必区分
//! 「没有策略」与「默认策略」；空策略表示不施加白名单与排除项，运行时用上游缺省。
//! C-3 的深度裁剪也在这一步完成：`depth >= max_nested_depth`、fork 形态（继承型，无论是否静默）、
//! 或定义已排除 `Agent` 工具时都不补派发工具。
//!
//! # 与定义层、执行层的边界
//!
//! 本层不收 `agent_type`、不查目录：定义解析由 `SubagentDefinition`（[`crate::subagent::definition`]）
//! 完成，本层只消费 [`ResolvedDefinition`]。执行、结果汇总、恢复都不在这里。

pub mod gate;

pub use gate::{DispatchGate, GateSlot};

use std::sync::Arc;

use agent_runtime_contracts::execution_and_scheduling::AgentPresenter;
use core_contracts::AgentId;
use subagent_contracts::SubagentError;
use subagent_contracts::subagent::{
    BoxFuture, CallerContext, DispatchInput, RunMode, SubagentForm,
};

use crate::config::GateSettings;
use crate::subagent::definition::{ResolvedDefinition, tools_for};

use crate::subagent::types::DispatchPlan;

/// 派发层端口：形态判定、深度计算与门控的唯一入口。
///
/// 对象安全（返回 [`BoxFuture`]），协调器只持有 `Arc<dyn SubagentDispatch>`；实现是
/// [`DispatchLayer`]。本 trait 不解析定义（那是 `SubagentDefinition`），也不执行计划。
pub trait SubagentDispatch: Send + Sync {
    /// 路由 + 形态判定 + 门控，产出执行计划与已占用的门控槽位。
    ///
    /// `resolved` 是定义层已解析好的定义，本方法不回查目录；步骤与顺序见模块文档。
    ///
    /// 失败约定：形态拒绝返回
    /// [`SubagentError::NestedAsyncSubagentNotAllowed`]（嵌套层请求后台或继承）
    /// 或 [`SubagentError::BackgroundUnavailable`]（继承型要求后台而宿主给不出）；
    /// 门控拒绝返回 [`SubagentError::NestedDepthExceeded`] 或
    /// [`SubagentError::ConcurrencyExceeded`]。任何失败都不产生计划、不占用槽位，
    /// 也不创建会话。
    fn route_and_gate<'a>(
        &'a self,
        resolved: ResolvedDefinition,
        input: &'a DispatchInput,
        caller: &'a CallerContext,
    ) -> BoxFuture<'a, Result<PlannedDispatch, SubagentError>>;
}

/// 执行计划与它已占用的门控槽位：两者同生同灭。
///
/// 槽位放在计划之外而不是 [`DispatchPlan`] 里：计划是执行层只读的纯数据（可克隆、可比较），
/// 槽位是一次性的并发预算凭据，混在一起会让计划没法当值传递。
#[derive(Debug)]
pub struct PlannedDispatch {
    /// 执行层只读的执行计划。
    pub plan: DispatchPlan,
    /// 本次派发已占用的并发槽位；协调器在 `execute` 返回后立即归还（裁决 48）。
    pub slot: GateSlot,
}

/// 派发层的实现：门控句柄、后台可用性快照与门控阈值快照。
///
/// 克隆共享同一份门控台账（[`DispatchGate`] 内部是 `Arc`），因此装配方可以把同一个层交给
/// 派发入口与诊断路径，而不必让某一方持有唯一所有权。
#[derive(Clone)]
pub struct DispatchLayer {
    /// 深度校验与并发计数的唯一入口。
    gate: Arc<DispatchGate>,
    /// 后台是否可用：任务运行时可用且门控没有整体禁用后台，构造时取快照。
    background_enabled: bool,
    /// 门控阈值快照；工具裁剪（C-3）需要 `max_nested_depth`，并发与深度校验在门控内部。
    gates: GateSettings,
}

impl DispatchLayer {
    /// 用门控句柄、门控阈值与任务运行时可用性构造派发层。
    ///
    /// `task_runtime_available` 由装配方按宿主真实能力给出（后台任务运行时未落地时为
    /// `false`）；与 `gates.background_tasks_disabled` 取「与」得到本层的后台可用性。
    pub fn new(gate: Arc<DispatchGate>, gates: GateSettings, task_runtime_available: bool) -> Self {
        Self {
            gate,
            background_enabled: task_runtime_available && !gates.background_tasks_disabled,
            gates,
        }
    }

    /// 形态判定（公开，便于单测）：不回查定义目录，不做门控。
    ///
    /// `caller_depth` 是**调用方**的深度（主会话为 0）；本方法不减也不加，深度由调用方给出，
    /// 好让单测不必先造一份门控台账。顺序见模块文档。
    pub fn decide_form(
        &self,
        input: &DispatchInput,
        resolved: &ResolvedDefinition,
        caller_depth: u32,
    ) -> Result<SubagentForm, SubagentError> {
        // ① 「想异步」：显式后台、继承型 fork，或定义声明后台。嵌套层只能同步，这一步先于降级
        //    与 fork 判定，因此嵌套请求不会被静默降级放行。
        let wants_async = resolved.background
            || matches!(input.run_mode, Some(RunMode::Background | RunMode::Fork));
        if caller_depth > 0 && wants_async {
            return Err(SubagentError::NestedAsyncSubagentNotAllowed);
        }
        // ② 静默请求不登记任务：形态只按请求落成，不借宿主后台能力做门控或降级。静默不是
        //    一种形态，因此这里不额外造变体——`Fork` 仍是继承型，`Background` 或声明后台的
        //    定义仍是后台；同步形态没有可静默的落盘与任务，请求静默直接拒绝。
        if input.silent.unwrap_or_default() {
            return match input.run_mode {
                Some(RunMode::Fork) => Ok(SubagentForm::InheritFork),
                Some(RunMode::Background) => Ok(SubagentForm::Background),
                // 显式同步请求没有静默语义：拒绝，而不是忽略 silent 或悄悄改成异步。
                Some(RunMode::Sync) => Err(SubagentError::SilentRequiresAsync),
                // 未给运行方式：定义声明后台就落成静默后台；否则会落成同步，同样拒绝。
                None if resolved.background => Ok(SubagentForm::Background),
                None => Err(SubagentError::SilentRequiresAsync),
            };
        }
        // ③ 可跟踪的继承型 fork：强制后台，宿主给不出后台时拒绝而不是降级。
        if matches!(input.run_mode, Some(RunMode::Fork)) {
            return if self.background_enabled {
                Ok(SubagentForm::InheritFork)
            } else {
                Err(SubagentError::BackgroundUnavailable)
            };
        }
        // ④ 其余异步请求：可用则后台，不可用降级为同步。
        if wants_async {
            return Ok(if self.background_enabled {
                SubagentForm::Background
            } else {
                SubagentForm::Sync
            });
        }
        // ⑤ 其余同步。
        Ok(SubagentForm::Sync)
    }
}

impl SubagentDispatch for DispatchLayer {
    /// 见 [`SubagentDispatch::route_and_gate`]。
    fn route_and_gate<'a>(
        &'a self,
        resolved: ResolvedDefinition,
        input: &'a DispatchInput,
        caller: &'a CallerContext,
    ) -> BoxFuture<'a, Result<PlannedDispatch, SubagentError>> {
        Box::pin(async move {
            // 1. 调用方深度：未登记意味着调用方不是本进程派发的（或本来就是主会话），按 0 处理。
            let caller_depth = self.gate.depth_of(&caller.agent_id).unwrap_or(0);
            // 2. 形态判定在门控之前：被形态规则拒绝的请求不 reserve。
            let form = self.decide_form(input, &resolved, caller_depth)?;
            // 3. 深度与槽位：拒绝同样发生在铸造标识与组装计划之前。
            let depth = caller_depth + 1;
            let slot = self.gate.reserve(&caller.session_id, depth)?;
            // 3.1 调用方显式值优先：定义只在未指定时生效。工具策略无论来自哪一侧都要过 C-3
            //     深度裁剪，覆盖不能绕过嵌套深度限制。
            let tool_policy = input
                .tool_policy
                .as_ref()
                .or(resolved.presenter.tool_policy.as_ref())
                .cloned();
            let permission_mode = match input.permission_mode.as_deref() {
                Some(name) => Some(permission_mode_name(name)?),
                None => resolved.presenter.permission_mode.clone(),
            };
            // 4. 标识与深度台账：执行层、结果通知与恢复都按这个标识索引。
            let agent_id = AgentId::from(uuid::Uuid::new_v4().to_string());
            self.gate.record_depth(&agent_id, depth);
            // 5. 组装计划：字段一次取齐，执行层不再回查定义目录。配置快照里写回本次实际
            //    生效的工具策略、权限模式与轮次；模型已由协调器按请求覆盖。
            let max_turns = input.max_turns.or(resolved.presenter.max_turns);
            let mut effective_tool_policy = tools_for(
                tool_policy.as_ref(),
                depth,
                self.gates.max_nested_depth,
                matches!(form, SubagentForm::InheritFork),
            );
            // 后台与继承型形态不允许把调用转到后台；同步形态不额外收窄。静默不改变这条：
            // 形态决定子代理能否再派发后台，静默只决定落不落盘。
            if matches!(form, SubagentForm::Background | SubagentForm::InheritFork) {
                effective_tool_policy.allow_background = Some(false);
            }
            let presenter = AgentPresenter {
                tool_policy: Some(effective_tool_policy),
                permission_mode,
                max_turns,
                ..resolved.presenter
            };
            let plan = DispatchPlan {
                agent_id,
                caller: caller.clone(),
                parent_session_id: caller.session_id.clone(),
                parent_agent_id: Some(caller.agent_id.clone()),
                depth,
                form,
                // 定义声明的 bubble 只在没有显式覆盖时生效：覆盖只接受六种会话模式。
                bubbles_asks: input.permission_mode.is_none() && resolved.bubbles_asks,
                definition_name: resolved.definition_name,
                system_prompt: input
                    .system_prompt
                    .clone()
                    .unwrap_or(resolved.system_prompt),
                presenter,
                isolation: input.isolation.or(resolved.isolation),
                cwd: input.cwd.clone(),
                input: input.clone(),
            };
            Ok(PlannedDispatch { plan, slot })
        })
    }
}

/// 校验调用方给的权限模式名，并保持定义侧的 camelCase 形态。
///
/// 定义文件与对外接口用 camelCase，会话参数用 `snake_case`；两者有意不同，由会话创建处
/// 转换。不认识的名称不猜：返回 [`SubagentError::InvalidMode`]。
fn permission_mode_name(name: &str) -> Result<String, SubagentError> {
    match name {
        "default" | "plan" | "acceptEdits" | "dontAsk" | "bypassPermissions" | "auto" => {
            Ok(name.to_owned())
        }
        _ => Err(SubagentError::InvalidMode {
            mode: name.to_owned(),
        }),
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/subagent/dispatch/tests.rs"]
mod tests;
