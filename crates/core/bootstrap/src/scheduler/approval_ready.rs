//! 汇总已决审批，数据库读取不占用异步调度线程。

use crate::ServerState;
use authorization_and_approval_contracts::{
    LinkedApprovalState, ReadyApproval, RuntimeApprovalStoreError,
};
use codeagent_plugin_agent_runtime::v1::application::TurnSnapshot;
use core_contracts::{TurnId, TurnState};
use std::collections::HashMap;
use tokio::task::{JoinHandle, spawn_blocking};

#[derive(Default)]
pub(super) struct ApprovalReady {
    task: Option<JoinHandle<Result<Vec<ReadyApproval>, RuntimeApprovalStoreError>>>,
    resolved: HashMap<TurnId, (i64, LinkedApprovalState)>,
}

impl ApprovalReady {
    pub(super) fn scan(&mut self, state: &ServerState, active: &[TurnSnapshot]) {
        if self.task.is_none()
            && active
                .iter()
                .any(|turn| turn.state == TurnState::WaitingApproval)
        {
            let state = state.clone();
            self.task = Some(spawn_blocking(move || {
                state
                    .runtime_approval()
                    .ok_or(RuntimeApprovalStoreError::Unavailable)?
                    .read_ready()
            }));
        }
    }

    pub(super) async fn complete(&mut self) {
        let Some(task) = &mut self.task else {
            return std::future::pending().await;
        };
        if let Ok(Ok(ready)) = task.await {
            self.resolved = ready
                .into_iter()
                .map(|entry| {
                    (
                        TurnId::from(entry.turn_id.as_str()),
                        (entry.waiting_version, entry.state),
                    )
                })
                .collect();
        }
        self.task = None;
    }

    pub(super) fn disposition(&self, turn: &TurnSnapshot) -> Option<LinkedApprovalState> {
        if turn.state != TurnState::WaitingApproval {
            return None;
        }
        self.resolved
            .get(&turn.turn_id)
            .filter(|(version, _)| *version == turn.state_version)
            .map(|(_, state)| *state)
    }

    pub(super) async fn drain(&mut self) {
        if self.task.is_some() {
            self.complete().await;
        }
    }

    pub(super) fn is_pending(&self) -> bool {
        self.task.is_some()
    }
}
