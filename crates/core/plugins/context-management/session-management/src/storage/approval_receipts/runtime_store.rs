//! 运行时审批端口复用既有绑定、回执和决定事务。

use super::{ApprovalDecisionRecord, SqliteStore, StorageError};
use crate::storage::SnapshotTrigger;
use authorization_and_approval_contracts::{
    ApprovalBindingRecord, ApprovalRenewalCommand, ApprovalRenewalPage, ApprovalRenewalReceipt,
    InflightApprovalQuery, InflightApprovalSnapshot, LinkedApprovalState, NewApprovalRequest,
    PendingRuntimeApproval, PolicyEvaluationAudit, ReadyApproval, RuntimeApprovalActor,
    RuntimeApprovalBinding, RuntimeApprovalDecision, RuntimeApprovalStore, RuntimeApprovalStoreError,
    StoredApprovalCheckpoint, VerifyRenewalCandidate,
};
use core_contracts::DurableTurnTransition;

impl RuntimeApprovalStore for SqliteStore {
    fn create_inflight_approval(
        &self,
        workspace_id: &str,
        approval: NewApprovalRequest<'_>,
    ) -> Result<InflightApprovalSnapshot, RuntimeApprovalStoreError> {
        self.create_inflight(workspace_id, approval)
            .map_err(decision_error)
    }

    fn inspect_inflight_approval(
        &self,
        query: InflightApprovalQuery<'_>,
    ) -> Result<InflightApprovalSnapshot, RuntimeApprovalStoreError> {
        self.inspect_inflight(query).map_err(read_error)
    }

    fn audit_policy_evaluation(
        &self,
        audit: PolicyEvaluationAudit<'_>,
    ) -> Result<(), RuntimeApprovalStoreError> {
        self.record_policy_evaluation(audit).map_err(decision_error)
    }

    fn create_legacy_approval(
        &self,
        approval: NewApprovalRequest<'_>,
    ) -> Result<(), RuntimeApprovalStoreError> {
        self.record_http_approval(approval).map_err(read_error)
    }

    fn verify_legacy_approval(
        &self,
        binding: &ApprovalBindingRecord<'_>,
        now: u64,
        affirming: bool,
    ) -> Result<(), RuntimeApprovalStoreError> {
        self.verify_http_approval(binding, now, affirming)
            .map_err(read_error)
    }

    fn pending(
        &self,
        session_id: &str,
        subject_id: &str,
    ) -> Result<Option<PendingRuntimeApproval>, RuntimeApprovalStoreError> {
        self.load_owned_pending_runtime_approval(session_id, subject_id)
            .map_err(|error| classify(error, RuntimeApprovalStoreError::Unavailable))
    }

    fn binding(
        &self,
        approval_id: &str,
    ) -> Result<Option<RuntimeApprovalBinding>, RuntimeApprovalStoreError> {
        Ok(self
            .load_runtime_approval_binding(approval_id)
            .map_err(decision_error)?
            .map(|record| RuntimeApprovalBinding {
                approval_id: record.approval_id,
                subject_id: record.subject_id,
                session_id: record.session_id,
                turn_id: record.turn_id,
                binding_digest: record.binding_digest,
            }))
    }

    fn replay_decision(
        &self,
        command: RuntimeApprovalDecision<'_>,
    ) -> Result<bool, RuntimeApprovalStoreError> {
        self.replay_http_approval(&record(command))
            .map_err(decision_error)
    }

    fn commit_decision(
        &self,
        command: RuntimeApprovalDecision<'_>,
        actor: RuntimeApprovalActor<'_>,
    ) -> Result<(), RuntimeApprovalStoreError> {
        let decision = record(command);
        match actor {
            RuntimeApprovalActor::Trusted => self.commit_http_approval(decision),
            RuntimeApprovalActor::OwnerDevice(device_id) => {
                self.commit_owned_runtime_approval(decision, device_id)
            }
        }
        .map_err(decision_error)
    }

    fn checkpoint(
        &self,
        turn_id: &str,
        waiting_version: i64,
    ) -> Result<Option<StoredApprovalCheckpoint>, RuntimeApprovalStoreError> {
        self.load_approval_checkpoint(turn_id, waiting_version)
            .map_err(read_error)
    }

    fn commit_waiting(
        &self,
        change: DurableTurnTransition<'_>,
        model_step: u32,
        sealed_json: &str,
        approval: Option<NewApprovalRequest<'_>>,
    ) -> Result<(), RuntimeApprovalStoreError> {
        match approval {
            Some(approval) => self.commit_approval_checkpoint_with_request(
                change.into(),
                model_step,
                sealed_json,
                approval,
            ),
            None => self.commit_approval_checkpoint(change.into(), model_step, sealed_json),
        }
        .map_err(decision_error)
    }

    fn consume_checkpoint(
        &self,
        change: DurableTurnTransition<'_>,
        checkpoint: &StoredApprovalCheckpoint,
        approval: Option<(ApprovalBindingRecord<'_>, u64)>,
    ) -> Result<(), RuntimeApprovalStoreError> {
        match approval {
            Some((binding, now)) => {
                self.consume_approved_checkpoint(change.into(), checkpoint, &binding, now)
            }
            None => self.consume_approval_checkpoint(change.into(), checkpoint),
        }
        .map_err(decision_error)
    }

    fn close_checkpoint(
        &self,
        change: DurableTurnTransition<'_>,
        checkpoint: &StoredApprovalCheckpoint,
        binding: ApprovalBindingRecord<'_>,
        disposition: LinkedApprovalState,
        promotion: Option<DurableTurnTransition<'_>>,
    ) -> Result<(), RuntimeApprovalStoreError> {
        self.close_linked_approval_checkpoint(
            change.into(),
            checkpoint,
            &binding,
            disposition,
            promotion.map(Into::into),
        )
        .map_err(decision_error)
    }

    fn replay_renewal(
        &self,
        command: &ApprovalRenewalCommand<'_>,
    ) -> Result<Option<ApprovalRenewalReceipt>, RuntimeApprovalStoreError> {
        self.replay_approval_renewal(command).map_err(read_error)
    }

    fn renewable_checkpoint(
        &self,
        command: &ApprovalRenewalCommand<'_>,
    ) -> Result<Option<StoredApprovalCheckpoint>, RuntimeApprovalStoreError> {
        self.load_renewable_approval_checkpoint(command)
            .map_err(read_error)
    }

    fn renew_checkpoint(
        &self,
        command: &ApprovalRenewalCommand<'_>,
        change: DurableTurnTransition<'_>,
        previous: &StoredApprovalCheckpoint,
        sealed_json: &str,
        approval: NewApprovalRequest<'_>,
    ) -> Result<(), RuntimeApprovalStoreError> {
        self.replace_expired_approval_checkpoint(
            command,
            change.into(),
            previous,
            sealed_json,
            approval,
        )
        .map_err(decision_error)
    }

    fn after_checkpoint_transition(
        &self,
        session_id: &str,
        snapshot_id: &str,
        schema: &str,
    ) -> Result<(), RuntimeApprovalStoreError> {
        if self.has_snapshot_commit_notifier() {
            return Ok(());
        }
        let now = self.current_utc_timestamp().map_err(read_error)?;
        self.capture_snapshot(
            session_id,
            snapshot_id,
            schema,
            SnapshotTrigger::Threshold,
            &now,
        )
        .map(|_| ())
        .map_err(read_error)
    }

    fn read_ready(&self) -> Result<Vec<ReadyApproval>, RuntimeApprovalStoreError> {
        self.ready_runtime_approvals().map_err(read_error)
    }

    fn suspend_checkpoint(
        &self,
        change: DurableTurnTransition<'_>,
        checkpoint: &StoredApprovalCheckpoint,
    ) -> Result<(), RuntimeApprovalStoreError> {
        self.suspend_expired_approval(change.into(), checkpoint)
            .map_err(decision_error)
    }

    fn renewal_candidates(
        &self,
        after: Option<&str>,
        verify: &mut VerifyRenewalCandidate<'_>,
    ) -> Result<ApprovalRenewalPage, RuntimeApprovalStoreError> {
        if self.runtime_fault().is_some() {
            return Err(RuntimeApprovalStoreError::Unavailable);
        }
        self.approval_renewal_candidates(after, verify)
            .map_err(read_error)
    }
}

fn record(command: RuntimeApprovalDecision<'_>) -> ApprovalDecisionRecord<'_> {
    let binding = command.binding;
    ApprovalDecisionRecord {
        binding: binding.as_record(),
        request_id: command.request_id,
        idempotency_key: command.idempotency_key,
        decision_digest: command.decision_digest,
        decision: command.decision.as_str(),
        turn_state_version: command.turn_state_version,
        now: command.now,
    }
}

fn decision_error(error: StorageError) -> RuntimeApprovalStoreError {
    // 决定路径只允许数据库明确证明未写入或已回滚的争用可以重试。
    classify(error, RuntimeApprovalStoreError::OutcomeUnknown)
}

fn classify(
    error: StorageError,
    unavailable: RuntimeApprovalStoreError,
) -> RuntimeApprovalStoreError {
    match error {
        StorageError::NotFound(_) => RuntimeApprovalStoreError::NotFound,
        StorageError::TurnConflict => RuntimeApprovalStoreError::StateConflict,
        StorageError::DuplicateIdempotency => RuntimeApprovalStoreError::IdempotencyConflict,
        StorageError::SessionRecoveryRequired => RuntimeApprovalStoreError::SessionRecoveryRequired,
        StorageError::WriteContention => RuntimeApprovalStoreError::WriteContention,
        _ => unavailable,
    }
}

fn read_error(error: StorageError) -> RuntimeApprovalStoreError {
    classify(error, RuntimeApprovalStoreError::Unavailable)
}
