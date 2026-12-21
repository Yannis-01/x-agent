//! 退出计划模式前的团队拦截：成员必须等 leader 批准，leader 自己直接退出。
//!
//! 上游权限插件在 `ExitPlanMode` 执行前派发 `permission.plan_mode.exit` waterfall；这里只把
//! 团队成员会话的结论改成 `Ask`，由权限插件走既有审批流程。权限插件仍然不认识 team。

use std::io;
use std::sync::Arc;

use agent_team_contracts::team::{AgentTeam, TeamRole};
use cordis_plugin_sdk::{Listener, PluginRunContext};
use core_contracts::SessionId;
use permission_contracts::{PlanModeExitDecision, PlanModeExitEvent, PlanModeExitRequest};

/// 成员需要 leader 审批；leader 与非团队会话直接放行。
pub(crate) fn decision_for(role: Option<TeamRole>) -> Option<PlanModeExitDecision> {
    (role == Some(TeamRole::Member)).then(|| {
        PlanModeExitDecision::Ask("leader approval is required before leaving plan mode".to_owned())
    })
}

/// 把计划退出监听挂到本次代次的 waterfall 上。
pub(crate) fn register(
    context: &PluginRunContext,
    team: Arc<dyn AgentTeam>,
) -> Result<(), io::Error> {
    context
        .on::<PlanModeExitEvent>(Listener::around(
            move |_, mut request: PlanModeExitRequest, next| {
                let team = Arc::clone(&team);
                Box::pin(async move {
                    let session = SessionId::from(request.session.as_str());
                    let role = team
                        .resolve_identity(&session)
                        .await
                        .ok()
                        .flatten()
                        .map(|identity| identity.role);
                    if let Some(decision) = decision_for(role) {
                        request.decision = decision;
                    }
                    next.run(request).await
                })
            },
        ))
        .map_err(|_| io::Error::other("the plan exit listener could not be registered"))?;
    Ok(())
}

#[cfg(test)]
#[path = "../../tests/unit/team/plan/tests.rs"]
mod tests;
