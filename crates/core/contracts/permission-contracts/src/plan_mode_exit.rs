//! 退出计划模式之前的拦截挂点：其他插件在会话离开 plan 模式之前决定是否需要审批。
//!
//! 事件是 waterfall：权限插件在 ExitPlanMode 工具执行前派发，每个监听器拿到上游当前的
//! [PlanModeExitRequest]，返回补充或修改后的请求交给下游。没有监听器时直接退出 plan 模式；
//! 有监听器把结论改成需要确认时，工具运行时发起询问，由审批插件等待用户决定，批准后才退出。

use cordis_plugin_sdk::Event;

/// permission.plan_mode.exit 的参数：即将退出 plan 模式的会话和当前结论。
///
/// session 是只读的路由事实，监听器不能借改写结论把拦截挪到别的会话。
#[derive(Clone, Debug, PartialEq)]
pub struct PlanModeExitRequest {
    /// 即将退出 plan 模式的会话。
    pub session: String,
    /// 上游当前给出的结论；第一个监听器看到的是 Allow。
    pub decision: PlanModeExitDecision,
}

/// 退出 plan 模式的结论。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlanModeExitDecision {
    /// 直接退出，不需要审批。
    Allow,
    /// 需要用户确认后才退出；载荷是询问原因。
    Ask(String),
    /// 拒绝退出；载荷是原因。
    Deny(String),
}

/// permission.plan_mode.exit：退出 plan 模式之前的 waterfall 事件。
pub struct PlanModeExitEvent;

impl Event for PlanModeExitEvent {
    const NAME: &'static str = "permission.plan_mode.exit";
    type Args = PlanModeExitRequest;
    type Output = PlanModeExitDecision;
}
