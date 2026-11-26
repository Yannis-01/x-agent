use agent_contracts::{
    ApprovalBindingRecord, ApprovalRenewalCommand, ApprovalRenewalPage, ApprovalRenewalReceipt,
    DurableTurnTransition, LinkedApprovalState, NewApprovalRequest, PendingRuntimeApproval,
    PolicyEvaluationAudit, ReadyApproval, RuntimeApprovalActor, RuntimeApprovalBinding,
    RuntimeApprovalDecision, RuntimeApprovalStore, RuntimeApprovalStoreError,
    StoredApprovalCheckpoint, VerifyRenewalCandidate,
};

use std::sync::Arc;

use cordis_kernel::Service;

pub struct RuntimeApprovalService(Arc<dyn RuntimeApprovalStore>);

impl RuntimeApprovalService {
    pub fn new(backend: Arc<dyn RuntimeApprovalStore>) -> Self {
        Self(backend)
    }
}

impl Service for RuntimeApprovalService {
    const NAME: &'static str = "codeagent.approvals.runtime";
}

impl RuntimeApprovalStore for RuntimeApprovalService {
    fn audit_policy_evaluation(
        &self,
        audit: PolicyEvaluationAudit<'_>,
    ) -> Result<(), RuntimeApprovalStoreError> {
        self.0.audit_policy_evaluation(audit)
    }
    fn create_legacy_approval(
        &self,
        approval: NewApprovalRequest<'_>,
    ) -> Result<(), RuntimeApprovalStoreError> {
        self.0.create_legacy_approval(approval)
    }
    fn verify_legacy_approval(
        &self,
        binding: &ApprovalBindingRecord<'_>,
        now: u64,
        affirming: bool,
    ) -> Result<(), RuntimeApprovalStoreError> {
        self.0.verify_legacy_approval(binding, now, affirming)
    }
    fn pending(
        &self,
        session_id: &str,
        subject_id: &str,
    ) -> Result<Option<PendingRuntimeApproval>, RuntimeApprovalStoreError> {
        self.0.pending(session_id, subject_id)
    }
    fn binding(
        &self,
        approval_id: &str,
    ) -> Result<Option<RuntimeApprovalBinding>, RuntimeApprovalStoreError> {
        self.0.binding(approval_id)
    }
    fn replay_decision(
        &self,
        command: RuntimeApprovalDecision<'_>,
    ) -> Result<bool, RuntimeApprovalStoreError> {
        self.0.replay_decision(command)
    }
    fn commit_decision(
        &self,
        command: RuntimeApprovalDecision<'_>,
        actor: RuntimeApprovalActor<'_>,
    ) -> Result<(), RuntimeApprovalStoreError> {
        self.0.commit_decision(command, actor)
    }
    fn checkpoint(
        &self,
        turn_id: &str,
        waiting_version: i64,
    ) -> Result<Option<StoredApprovalCheckpoint>, RuntimeApprovalStoreError> {
        self.0.checkpoint(turn_id, waiting_version)
    }
    fn commit_waiting(
        &self,
        change: DurableTurnTransition<'_>,
        model_step: u32,
        sealed_json: &str,
        approval: Option<NewApprovalRequest<'_>>,
    ) -> Result<(), RuntimeApprovalStoreError> {
        self.0
            .commit_waiting(change, model_step, sealed_json, approval)
    }
    fn consume_checkpoint(
        &self,
        change: DurableTurnTransition<'_>,
        checkpoint: &StoredApprovalCheckpoint,
        approval: Option<(ApprovalBindingRecord<'_>, u64)>,
    ) -> Result<(), RuntimeApprovalStoreError> {
        self.0.consume_checkpoint(change, checkpoint, approval)
    }
    fn close_checkpoint(
        &self,
        change: DurableTurnTransition<'_>,
        checkpoint: &StoredApprovalCheckpoint,
        binding: ApprovalBindingRecord<'_>,
        disposition: LinkedApprovalState,
        promotion: Option<DurableTurnTransition<'_>>,
    ) -> Result<(), RuntimeApprovalStoreError> {
        self.0
            .close_checkpoint(change, checkpoint, binding, disposition, promotion)
    }
    fn replay_renewal(
        &self,
        command: &ApprovalRenewalCommand<'_>,
    ) -> Result<Option<ApprovalRenewalReceipt>, RuntimeApprovalStoreError> {
        self.0.replay_renewal(command)
    }
    fn renewable_checkpoint(
        &self,
        command: &ApprovalRenewalCommand<'_>,
    ) -> Result<Option<StoredApprovalCheckpoint>, RuntimeApprovalStoreError> {
        self.0.renewable_checkpoint(command)
    }
    fn renew_checkpoint(
        &self,
        command: &ApprovalRenewalCommand<'_>,
        change: DurableTurnTransition<'_>,
        previous: &StoredApprovalCheckpoint,
        sealed_json: &str,
        approval: NewApprovalRequest<'_>,
    ) -> Result<(), RuntimeApprovalStoreError> {
        self.0
            .renew_checkpoint(command, change, previous, sealed_json, approval)
    }
    fn after_checkpoint_transition(
        &self,
        session_id: &str,
        snapshot_id: &str,
        schema: &str,
    ) -> Result<(), RuntimeApprovalStoreError> {
        self.0
            .after_checkpoint_transition(session_id, snapshot_id, schema)
    }
    fn read_ready(&self) -> Result<Vec<ReadyApproval>, RuntimeApprovalStoreError> {
        self.0.read_ready()
    }
    fn suspend_checkpoint(
        &self,
        change: DurableTurnTransition<'_>,
        checkpoint: &StoredApprovalCheckpoint,
    ) -> Result<(), RuntimeApprovalStoreError> {
        self.0.suspend_checkpoint(change, checkpoint)
    }
    fn renewal_candidates(
        &self,
        after: Option<&str>,
        verify: &mut VerifyRenewalCandidate<'_>,
    ) -> Result<ApprovalRenewalPage, RuntimeApprovalStoreError> {
        self.0.renewal_candidates(after, verify)
    }
}
