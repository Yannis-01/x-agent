//! 把一份派发计划翻译成运行时的 [`AgentOptions`]。
//!
//! 各执行形态与续命共用这一份装配：来源固定为 [`SOURCE`]，执行形态由
//! [`DispatchPlan::form`] 写进 `agent_kind`，后台与两种 fork 在工具策略上关闭后台能力
//! （`ToolPolicy::allow_background`）。执行层不再各自拼选项，运行时只按这些字段工作。

use agent_coordination_contracts::subagent::SubagentForm;
use agent_runtime_contracts::execution_and_scheduling::{
    AgentId as RuntimeAgentId, AgentKind, AgentOptions, ToolPolicy,
};

use super::types::DispatchPlan;

/// 子代理来源标识：参与实例复用比较，用来区分“派发出来的实例”与其他来源。
///
/// 各执行形态共用这一个来源值；形态本身由 `AgentOptions::agent_kind` 表达，见
/// [`agent_options`]。
pub(crate) const SOURCE: &str = "subagent";

/// 未声明 `agent_type` 时的类型名，与定义层的内置兜底保持一致。
const GENERAL_PURPOSE: &str = "general-purpose";

/// 把计划里的执行选项翻译成运行时 [`AgentOptions`]。
///
/// 字段一一对应：身份取计划里的标识（标识类型不同，只换类型不改值）；`agent_type` 取请求
/// 原始值，未声明时按通用代理；系统提示原样透传；`extras` 留空，因为定义层目前不产生扩展值；
/// `source` 固定 [`SOURCE`]，使实例复用比较能识别来源；`agent_kind` 按 [`DispatchPlan::form`]
/// 取形态，运行时会把它带进事件；工具策略在定义给出的名单上按形态关闭后台能力，见
/// [`tool_policy_for`]。
///
/// 模型在计划里已经是运行期形状（含推理强度与输出上限），这里只做克隆，不再跨契约转换。
///
/// 各执行形态共用这一份翻译：后台原样使用，两种 fork 只覆写 `agent_id` 与 `parent_agent_id`
/// （子会话由分叉产生）。
pub(crate) fn agent_options(plan: &DispatchPlan) -> AgentOptions {
    AgentOptions {
        agent_id: RuntimeAgentId::from(plan.agent_id.as_str()),
        parent_agent_id: plan
            .parent_agent_id
            .as_ref()
            .map(|agent_id| RuntimeAgentId::from(agent_id.as_str())),
        agent_name: plan.definition_name.clone(),
        agent_type: plan
            .input
            .agent_type
            .clone()
            .unwrap_or_else(|| GENERAL_PURPOSE.to_owned()),
        agent_kind: Some(agent_kind(plan.form)),
        system_prompt: plan.system_prompt.clone(),
        extras: Default::default(),
        presenter: agent_runtime_contracts::execution_and_scheduling::AgentPresenter {
            tool_policy: tool_policy_for(plan),
            model: plan.model.clone(),
            ..Default::default()
        },
        source: SOURCE.to_owned(),
    }
}

/// 执行形态到运行时 [`AgentKind`] 的映射；主代理不经过这里。
fn agent_kind(form: SubagentForm) -> AgentKind {
    match form {
        SubagentForm::Sync => AgentKind::Sync,
        SubagentForm::Background => AgentKind::Background,
        SubagentForm::InheritFork => AgentKind::InheritFork,
        // 运行时没有「静默」这一档：静默 fork 复用 fork 的形态。
        SubagentForm::SilentFork => AgentKind::InheritFork,
    }
}

/// 计划里的工具策略，再按形态写入后台能力：后台与继承型 fork 子代理不得把调用转到后台。
///
/// 同步形态原样返回（`None` 保持 `None`），不给工具面增加任何约束；另外两种形态在定义给出
/// 的策略上写 `allow_background = Some(false)`，没有策略时补一份空策略来承载这个能力位。
fn tool_policy_for(plan: &DispatchPlan) -> Option<ToolPolicy> {
    let mut policy = plan.tool_policy.clone();
    if matches!(
        plan.form,
        SubagentForm::Background | SubagentForm::InheritFork | SubagentForm::SilentFork
    ) {
        policy
            .get_or_insert_with(ToolPolicy::default)
            .allow_background = Some(false);
    }
    policy
}

#[cfg(test)]
#[path = "../../tests/unit/subagent/run_options/tests.rs"]
mod tests;
