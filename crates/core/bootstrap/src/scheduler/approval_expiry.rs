//! 单路观察持久审批检查点的时限并提交暂停事实。

use crate::{
    ServerState,
    persistence::durable_write,
    turn_runner::{TurnRunnerError, capture_snapshot, selected_store},
};
use authorization_and_approval_contracts::StoredApprovalCheckpoint;
use codeagent_plugin_agent_runtime::v1::agent_loop::{
    CheckpointSealKey, TurnCheckpoint, WaitingCheckpointBinding,
};
use codeagent_plugin_agent_runtime::v1::application::TurnSnapshot;
use core_contracts::{TurnId, TurnState};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};
use tokio::task::JoinHandle;

const STORAGE_RETRY_DELAY: Duration = Duration::from_secs(1);

#[derive(Clone, Copy)]
struct VerifiedDeadline {
    deadline: Instant,
    fingerprint: [u8; 32],
}

#[derive(Clone, Copy)]
enum Observation {
    Verified(VerifiedDeadline),
    RetryAt(Instant),
    Closed,
}

impl Observation {
    fn due(self, now: Instant) -> bool {
        match self {
            Self::Verified(verified) => now >= verified.deadline,
            Self::RetryAt(deadline) => now >= deadline,
            Self::Closed => false,
        }
    }

    fn verified(self) -> Option<VerifiedDeadline> {
        match self {
            Self::Verified(verified) => Some(verified),
            _ => None,
        }
    }
}

struct PendingCheck {
    turn_id: TurnId,
    version: i64,
    task: JoinHandle<Result<Option<VerifiedDeadline>, TurnRunnerError>>,
}

pub(super) struct ApprovalExpiry<'a> {
    key: Option<&'a CheckpointSealKey>,
    observed: HashMap<TurnId, (i64, Observation)>,
    pending: Option<PendingCheck>,
}

impl<'a> ApprovalExpiry<'a> {
    pub(super) fn new(key: Option<&'a CheckpointSealKey>) -> Self {
        Self {
            key,
            observed: HashMap::new(),
            pending: None,
        }
    }

    pub(super) fn schedule(&mut self, state: &ServerState, active: &[TurnSnapshot]) {
        let Some(key) = self.key else { return };
        if self.pending.is_some() {
            return;
        }
        let waiting: HashMap<_, _> = active
            .iter()
            .filter(|turn| turn.state == TurnState::WaitingApproval)
            .map(|turn| (&turn.turn_id, turn.state_version))
            .collect();
        self.observed
            .retain(|id, (version, _)| waiting.get(id) == Some(version));
        let now = Instant::now();
        let Some(turn) = active.iter().find(|turn| {
            turn.state == TurnState::WaitingApproval
                && self
                    .observed
                    .get(&turn.turn_id)
                    .is_none_or(|(_, observation)| observation.due(now))
        }) else {
            return;
        };
        let verified = self
            .observed
            .get(&turn.turn_id)
            .and_then(|(_, observation)| observation.verified());
        let state = state.clone();
        let key = key.clone();
        let turn = turn.clone();
        self.pending = Some(PendingCheck {
            turn_id: turn.turn_id.clone(),
            version: turn.state_version,
            task: tokio::task::spawn_blocking(move || observe(&state, &turn, &key, verified)),
        });
    }

    pub(super) async fn complete(&mut self) {
        let Some(check) = self.pending.as_mut() else {
            return std::future::pending::<()>().await;
        };
        let result = (&mut check.task).await;
        let check = self.pending.take().expect("pending approval check");
        let observation = match result {
            Ok(Ok(Some(verified))) => Observation::Verified(verified),
            Ok(Ok(None)) => Observation::Closed,
            Ok(Err(error @ TurnRunnerError::Checkpoint(_))) => {
                // 无法验签或恢复时限的记录保留原状态，供显式恢复流程诊断。
                tracing::warn!(turn_id = %check.turn_id, %error, "approval deadline could not be verified");
                Observation::Closed
            }
            Ok(Err(error)) => {
                tracing::warn!(turn_id = %check.turn_id, %error, "approval expiry check failed");
                Observation::RetryAt(Instant::now() + STORAGE_RETRY_DELAY)
            }
            Err(_) => Observation::RetryAt(Instant::now() + STORAGE_RETRY_DELAY),
        };
        self.observed
            .insert(check.turn_id, (check.version, observation));
    }

    pub(super) async fn drain(&mut self) {
        if self.pending.is_some() {
            self.complete().await;
        }
    }

    pub(super) fn is_pending(&self) -> bool {
        self.pending.is_some()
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
    let fingerprint = fingerprint(&record);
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

fn fingerprint(record: &StoredApprovalCheckpoint) -> [u8; 32] {
    let mut hash = Sha256::new();
    for part in [
        &record.checkpoint_id,
        &record.turn_id,
        &record.session_id,
        &record.workspace_id,
        &record.owner_id,
        &record.sealed_json,
    ] {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part);
    }
    hash.update(record.waiting_version.to_be_bytes());
    hash.finalize().into()
}
