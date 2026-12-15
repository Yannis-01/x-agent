//! `context_history_prune` 的单元测试：per-session 粘性周期状态。

use super::*;

fn session(id: &str) -> SessionId {
    SessionId::from(id)
}

#[test]
fn marks_applied_stages_with_double_placement() {
    let states = SessionCycleStates::new();
    let id = session("s1");
    assert_eq!(states.state(&id), CycleState::default());
    // 软档只置软档。
    states.mark_applied(&id, HistoryPruneStage::Soft);
    assert_eq!(
        states.state(&id),
        CycleState {
            soft_applied: true,
            hard_applied: false,
        }
    );
    // 硬档决策双置位。
    states.mark_applied(&id, HistoryPruneStage::Hard);
    assert_eq!(
        states.state(&id),
        CycleState {
            soft_applied: true,
            hard_applied: true,
        }
    );
    // None 不置位。
    states.mark_applied(&id, HistoryPruneStage::None);
    assert!(states.state(&id).hard_applied);
}

#[test]
fn resets_and_forgets_by_session() {
    let states = SessionCycleStates::new();
    let first = session("s1");
    let second = session("s2");
    states.mark_applied(&first, HistoryPruneStage::Hard);
    states.mark_applied(&second, HistoryPruneStage::Soft);
    assert_eq!(states.tracked(), 2_usize);
    // 重置返回重置前状态，且只影响该会话。
    let before = states.reset(&first);
    assert!(before.hard_applied);
    assert_eq!(states.state(&first), CycleState::default());
    assert!(states.state(&second).soft_applied);
    // 丢弃会话状态。
    assert!(states.forget(&second));
    assert!(!states.forget(&second));
    assert_eq!(states.tracked(), 1_usize);
}

#[test]
fn cycle_state_reports_applied_stage() {
    let state = CycleState {
        soft_applied: true,
        hard_applied: false,
    };
    assert_eq!(state.applied_stage(), HistoryPruneStage::Soft);
    let state = CycleState {
        soft_applied: true,
        hard_applied: true,
    };
    assert_eq!(state.applied_stage(), HistoryPruneStage::Hard);
    assert_eq!(
        CycleState::default().applied_stage(),
        HistoryPruneStage::None
    );
    assert_eq!(HistoryPruneStage::None.rank(), 0_u8);
    assert_eq!(HistoryPruneStage::Soft.rank(), 1_u8);
    assert_eq!(HistoryPruneStage::Hard.rank(), 2_u8);
}

#[test]
fn unchanged_result_reports_no_prune() {
    let messages = vec![Message::User(
        context_management_contracts::session::ConversationMessageExt::new(vec![]),
    )];
    let result = HistoryPruneResult::unchanged(&messages);
    assert_eq!(result.stage, HistoryPruneStage::None);
    assert!(!result.did_prune());
    assert_eq!(result.messages.len(), messages.len());
}
