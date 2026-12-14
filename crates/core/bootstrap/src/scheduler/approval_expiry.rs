//! 单路观察持久审批检查点的时限并提交暂停事实。
//!
//! 到期观察、已验证时限与重试节奏由审批插件 `approval::expiry` 提供。检查点验签、
//! 应用锁和暂停事务依赖组合根私有的 `ServerState`、`CheckpointSealKey` 与 Turn 快照，
//! 因此保留在此；所需接口是按 Turn 与等待版本读取并验签检查点，以及带持久化回调的
//! Turn 状态迁移。

use crate::mock_runtime::agent_loop::{
    CheckpointSealKey, TurnCheckpoint, WaitingCheckpointBinding,
};
use crate::mock_runtime::application::TurnSnapshot;
use crate::{
    ServerState,
    persistence::durable_write,
    turn_runner::{TurnRunnerError, capture_snapshot, selected_store},
};
use codeagent_plugin_authorization_and_approval::plugin::approval::expiry::{
    ApprovalExpiry as PluginApprovalExpiry, ExpiryFailure, VerifiedDeadline, checkpoint_fingerprint,
};
use core_contracts::{TurnId, TurnState};
use std::{sync::Arc, time::Instant};
use tokio::task::spawn_blocking;

pub(super) struct ApprovalExpiry<'a> {
    key: Option<&'a CheckpointSealKey>,
    observed: PluginApprovalExpiry<TurnRunnerError>,
}

impl<'a> ApprovalExpiry<'a> {
    pub(super) fn new(key: Option<&'a CheckpointSealKey>) -> Self {
        Self {
            key,
            observed: PluginApprovalExpiry::new(),
        }
    }

    pub(super) fn schedule(&mut self, state: &ServerState, active: &[TurnSnapshot]) {
        let Some(key) = self.key else {
            return;
        };
        if self.observed.is_pending() {
            return;
        }
        let waiting: Arc<[TurnSnapshot]> = active
            .iter()
            .filter(|turn| turn.state == TurnState::WaitingApproval)
            .cloned()
            .collect();
        let versions: Vec<(TurnId, i64)> = waiting
            .iter()
            .map(|turn| (turn.turn_id.clone(), turn.state_version))
            .collect();
        let state = state.clone();
        let key = key.clone();
        let snapshots = waiting.clone();
        self.observed.schedule(
            &versions,
            Instant::now(),
            move |turn_id, version, verified| {
                let turn = snapshots
                    .iter()
                    .find(|turn| turn.turn_id == turn_id && turn.state_version == version)
                    .cloned()
                    .expect("selected waiting turn");
                spawn_blocking(move || observe(&state, &turn, &key, verified))
            },
        );
    }

    pub(super) async fn complete(&mut self) {
        self.observed
            .complete(|error, turn_id| match error {
                TurnRunnerError::Checkpoint(_) => {
                    // 无法验签或恢复时限的记录保留原状态，供显式恢复流程诊断。
                    tracing::warn!(
                        turn_id = %turn_id,
                        %error,
                        "approval deadline could not be verified"
                    );
                    ExpiryFailure::Closed
                }
                other => {
                    tracing::warn!(
                        turn_id = %turn_id,
                        %other,
                        "approval expiry check failed"
                    );
                    ExpiryFailure::Retry
                }
            })
            .await;
    }

    pub(super) async fn drain(&mut self) {
        if self.observed.is_pending() {
            self.complete().await;
        }
    }

    pub(super) fn is_pending(&self) -> bool {
        self.observed.is_pending()
    }
}

fn observe(
    state: &ServerState,
    turn: &TurnSnapshot,
    key: &CheckpointSealKey,
    verified: Option<VerifiedDeadline>,
) -> Result<Option<VerifiedDeadline>, TurnRunnerError> {
    let store = selected_store(state)?;
    let Some(record) = store
        .checkpoint(turn.turn_id.as_str(), turn.state_version)
        .map_err(TurnRunnerError::CheckpointStorage)?
    else {
        return Ok(None);
    };
    let fingerprint = checkpoint_fingerprint(&record);
    if !verified.is_some_and(|previous| {
        previous.fingerprint == fingerprint && Instant::now() >= previous.deadline
    }) {
        let binding = WaitingCheckpointBinding {
            turn_id: &record.turn_id,
            session_id: &record.session_id,
            workspace_id: &record.workspace_id,
            subject_id: &record.owner_id,
            waiting_version: record.waiting_version,
        };
        if let Some(deadline) = TurnCheckpoint::waiting_deadline(key, &record.sealed_json, binding)
            .map_err(TurnRunnerError::Checkpoint)?
        {
            return Ok(Some(VerifiedDeadline {
                deadline,
                fingerprint,
            }));
        }
    }
    // 验签后的原始绑定和内容仍须在持久化写事务中匹配，避免取消与过期竞态。
    let mut app = state
        .lock_app()
        .map_err(|_| TurnRunnerError::StateUnavailable)?;
    let expired = app.transition_turn_with(
        &turn.turn_id,
        turn.state_version,
        TurnState::Suspended,
        |change, _| {
            store
                .suspend_checkpoint(durable_write(change), &record)
                .map_err(TurnRunnerError::CheckpointStorage)
        },
    )?;
    drop(app);
    capture_snapshot(store, &expired);
    Ok(None)
}
