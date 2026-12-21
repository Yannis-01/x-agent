//! 计划退出拦截的纯判定：成员需要审批，leader 与非团队会话放行。

use super::*;
use permission_contracts::PlanModeExitDecision;

#[test]
fn a_member_must_wait_for_the_leader() {
    assert_eq!(
        decision_for(Some(TeamRole::Member)),
        Some(PlanModeExitDecision::Ask(
            "leader approval is required before leaving plan mode".to_owned()
        ))
    );
}

#[test]
fn the_leader_and_non_team_sessions_exit_normally() {
    assert_eq!(decision_for(Some(TeamRole::Leader)), None);
    assert_eq!(decision_for(None), None);
}
