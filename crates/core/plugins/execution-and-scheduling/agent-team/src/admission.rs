//! 输入准入监听：只守护本层实例（团队成员）的身份，其它实例直接放行。
//!
//! Runtime 不判断「哪些实例归谁管」，准入 waterfall 也默认放行；这里补上本层需要的唯一约束：
//! 一条输入不能把本层实例的身份改写成别的形状（改身份必须 `dispose` 后重建）。
//! 判断口径是「本次请求声明的身份」对比「实例当前的身份」，而不是对比本层合成的期望值——
//! 后者会把宿主装配的 leader 会话上的每一条用户输入都误拒。
//!
//! 拆分备注（2026-12-16）：子代理实例由 `subagent` 插件的准入监听守护（判据
//! `subagent::execution::options::SOURCE`），两侧人群不相交、各自注册监听。
//!
//! [`owns`] 与 [`identity_conflict`] 是公开的比较函数：v2 路径经准入 waterfall 消费它们；
//! kernel 背书 facade（PR-9，core-bootstrap `runtime_facade`）不派发该 waterfall，直接复用
//! 同一对函数做实例身份守护，两条提供方路径的拒绝口径因此逐字段一致。

use agent_runtime_contracts::execution_and_scheduling::{AgentError, AgentOptions};
use agent_runtime_contracts::services::execution_and_scheduling::events as ev;
use cordis_plugin_sdk::{Listener, PluginRunContext};

/// 这个实例是否由本层装配：来源是团队，或带团队身份的 `extras` 键。
///
/// 公开供 kernel facade 复用（见模块文档）：只有本层装配的实例才受身份守护，
/// 其它实例（宿主装配的主会话、子代理插件装配的派发实例）直接放行。
pub fn owns(options: &AgentOptions) -> bool {
    options.source == crate::team::lifecycle::TEAM_SOURCE
        || options
            .extras
            .contains_key(crate::team::lifecycle::EXTRA_TEAM)
}

/// 本次请求是否改写了本层实例的身份字段。
///
/// 只比身份字段：`model`、`system_prompt`、`tool_policy` 是运行期旋钮，由 Runtime 的默认合并规则刷新。
/// `agent_kind` 是派生形态，成员轮次在实例存续期内不会互换，因此算身份。
///
/// 公开供 kernel facade 复用（见模块文档）：比较口径与 v2 准入监听逐字段一致。
pub fn identity_conflict(current: &AgentOptions, requested: &AgentOptions) -> bool {
    current.agent_id != requested.agent_id
        || current.parent_agent_id != requested.parent_agent_id
        || current.agent_name != requested.agent_name
        || current.agent_type != requested.agent_type
        || current.agent_kind != requested.agent_kind
        || current.source != requested.source
        || current.extras != requested.extras
}

/// 把监听器挂到本次代次的准入 waterfall 上。
pub(crate) fn register(ctx: &PluginRunContext) -> Result<(), std::io::Error> {
    ctx.on::<ev::AgentInputAdmissionWaterfall>(Listener::around(
        |_, admission: ev::AgentInputAdmission, next| {
            Box::pin(async move {
                let reject = owns(&admission.current)
                    && identity_conflict(&admission.current, &admission.requested);
                if reject {
                    return Ok(Err(AgentError::AgentOptionsConflict));
                }
                next.run(admission).await
            })
        },
    ))
    .map_err(|_| std::io::Error::other("the input admission listener could not be registered"))?;
    Ok(())
}

#[cfg(test)]
#[path = "../tests/unit/admission.rs"]
mod tests;
