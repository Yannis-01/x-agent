//! 汇总已决审批，数据库读取不占用异步调度线程。
//!
//! 扫描任务与按等待版本缓存的终态由审批插件 `approval::ready` 提供；存储后端的选择
//! 仍由组合根通过注入的读取回调完成，避免插件依赖 `ServerState`。

use crate::ServerState;
use crate::mock_runtime::application::TurnSnapshot;
use authorization_and_approval_contracts::{LinkedApprovalState, RuntimeApprovalStoreError};
use codeagent_plugin_authorization_and_approval::plugin::approval::ready::ReadyApprovals;
use core_contracts::TurnState;

#[derive(Default)]
pub(super) struct ApprovalReady {
    resolved: ReadyApprovals,
}

impl ApprovalReady {
    pub(super) fn scan(&mut self, state: &ServerState, active: &[TurnSnapshot]) {
        let waiting = active
            .iter()
            .any(|turn| turn.state == TurnState::WaitingApproval);
        if !waiting || self.resolved.is_pending() {
            return;
        }
        let state = state.clone();
        self.resolved.scan(waiting, move || {
            state
                .runtime_approval()
                .ok_or(RuntimeApprovalStoreError::Unavailable)?
                .read_ready()
        });
    }

    pub(super) async fn complete(&mut self) {
        self.resolved.complete().await;
    }

    pub(super) fn disposition(&self, turn: &TurnSnapshot) -> Option<LinkedApprovalState> {
        if turn.state != TurnState::WaitingApproval {
            return None;
        }
        self.resolved.disposition(&turn.turn_id, turn.state_version)
    }

    pub(super) async fn drain(&mut self) {
        self.resolved.drain().await;
    }

    pub(super) fn is_pending(&self) -> bool {
        self.resolved.is_pending()
    }
}
