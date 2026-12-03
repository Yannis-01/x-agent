//! 持久化恢复记录到应用动作的确定性转换。

use crate::v1::recovery::model::RecoveryAction;
use agent_runtime_contracts::recovery::{RecoverableTurn, RecoveryState};

pub(crate) fn build_actions(
    state: RecoveryState,
    turns: &[RecoverableTurn],
) -> Vec<RecoveryAction> {
    turns
        .iter()
        .map(|turn| {
            // 调用未确认或已在对账的 Turn，即使在维护状态也保留对账义务。
            if turn.active_invocation_id.is_some() || turn.state == "Reconcile" {
                RecoveryAction::Reconcile {
                    turn_id: turn.turn_id.clone(),
                    session_id: turn.session_id.clone(),
                    state_version: turn.state_version,
                }
            } else if state == RecoveryState::Ready {
                match turn.state.as_str() {
                    "WaitingApproval" => RecoveryAction::AwaitApproval {
                        turn_id: turn.turn_id.clone(),
                        session_id: turn.session_id.clone(),
                        state_version: turn.state_version,
                    },
                    "Running" | "Committing" => RecoveryAction::Reconcile {
                        turn_id: turn.turn_id.clone(),
                        session_id: turn.session_id.clone(),
                        state_version: turn.state_version,
                    },
                    "Recovering" => RecoveryAction::Resume {
                        turn_id: turn.turn_id.clone(),
                        session_id: turn.session_id.clone(),
                        state_version: turn.state_version,
                    },
                    _ => suspend(turn),
                }
            } else {
                suspend(turn)
            }
        })
        .collect()
}

fn suspend(turn: &RecoverableTurn) -> RecoveryAction {
    RecoveryAction::Suspend {
        turn_id: turn.turn_id.clone(),
        session_id: turn.session_id.clone(),
        state_version: turn.state_version,
    }
}
