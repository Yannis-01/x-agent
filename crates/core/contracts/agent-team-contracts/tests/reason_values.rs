//! 空闲原因与退出原因的契约取值。
//!
//! 规格要求空闲原因为「可用 / 被打断 / 失败」，退出原因为「正常退出 / 被强制终止 / 团队解散」；
//! 这两个枚举是对外取值域的一部分，序列化值必须稳定。

use agent_team_contracts::team::{IdleReason, TerminateReason};

#[test]
fn idle_reason_exposes_the_three_required_values() {
    assert_eq!(
        serde_json::to_value(IdleReason::TurnFinished).unwrap(),
        "turn_finished"
    );
    assert_eq!(
        serde_json::to_value(IdleReason::Interrupted).unwrap(),
        "interrupted"
    );
    assert_eq!(serde_json::to_value(IdleReason::Failed).unwrap(), "failed");
    // 现状额外值保留，避免旧档案与旧客户端失效。
    assert_eq!(
        serde_json::to_value(IdleReason::Blocked).unwrap(),
        "blocked"
    );
}

#[test]
fn terminate_reason_appends_normal_exit_without_renaming_existing_values() {
    assert_eq!(
        serde_json::to_value(TerminateReason::NormalExit).unwrap(),
        "normal_exit"
    );
    assert_eq!(
        serde_json::to_value(TerminateReason::Terminated).unwrap(),
        "terminated"
    );
    assert_eq!(
        serde_json::to_value(TerminateReason::Disbanded).unwrap(),
        "disbanded"
    );
}
