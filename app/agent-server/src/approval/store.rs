//! 运行时审批的代次绑定与可信存储端口。

use agent_contracts::{
    ApprovalBindingRecord, ApprovalRenewalCommand, ApprovalRenewalPage, ApprovalRenewalReceipt,
    DurableTurnTransition, LinkedApprovalState, NewApprovalRequest, PendingRuntimeApproval,
    PolicyEvaluationAudit, ReadyApproval, RuntimeApprovalActor, RuntimeApprovalBinding,
    RuntimeApprovalDecision, RuntimeApprovalStore, RuntimeApprovalStoreError,
    StoredApprovalCheckpoint, VerifyRenewalCandidate,
};
use cordis_kernel::{
    ApplyContext, GenerationCancellation, InjectSpec, Plugin, ResourceError, Service,
};
use std::{convert::Infallible, sync::Arc};

#[cfg(test)]
#[path = "../../tests/unit/approval/store/tests.rs"]
mod tests;

pub(crate) struct RuntimeApprovalService {
    backend: Arc<dyn RuntimeApprovalStore>,
    cancellation: GenerationCancellation,
}

impl Service for RuntimeApprovalService {
    const NAME: &'static str = "codeagent.approvals.runtime";
}

impl RuntimeApprovalService {
    fn backend(&self) -> Result<&dyn RuntimeApprovalStore, RuntimeApprovalStoreError> {
        if self.cancellation.is_cancelled() {
            return Err(RuntimeApprovalStoreError::Unavailable);
        }
        // 已接纳的同步事务由后端自行提交或回滚。退役后拒绝新读取与写入。
        Ok(self.backend.as_ref())
    }
}

impl RuntimeApprovalStore for RuntimeApprovalService {
    fn audit_policy_evaluation(
        &self,
        audit: PolicyEvaluationAudit<'_>,
    ) -> Result<(), RuntimeApprovalStoreError> {
        self.backend()?.audit_policy_evaluation(audit)
    }

    fn create_legacy_approval(
        &self,
        approval: NewApprovalRequest<'_>,
    ) -> Result<(), RuntimeApprovalStoreError> {
        self.backend()?.create_legacy_approval(approval)
    }

    fn verify_legacy_approval(
        &self,
        binding: &ApprovalBindingRecord<'_>,
        now: u64,
        affirming: bool,
    ) -> Result<(), RuntimeApprovalStoreError> {
        self.backend()?
            .verify_legacy_approval(binding, now, affirming)
    }

    fn pending(
        &self,
        session_id: &str,
        subject_id: &str,
    ) -> Result<Option<PendingRuntimeApproval>, RuntimeApprovalStoreError> {
        self.backend()?.pending(session_id, subject_id)
    }

    fn binding(
        &self,
        approval_id: &str,
    ) -> Result<Option<RuntimeApprovalBinding>, RuntimeApprovalStoreError> {
        self.backend()?.binding(approval_id)
    }

    fn replay_decision(
        &self,
        command: RuntimeApprovalDecision<'_>,
    ) -> Result<bool, RuntimeApprovalStoreError> {
        self.backend()?.replay_decision(command)
    }

    fn commit_decision(
        &self,
        command: RuntimeApprovalDecision<'_>,
        actor: RuntimeApprovalActor<'_>,
    ) -> Result<(), RuntimeApprovalStoreError> {
        self.backend()?.commit_decision(command, actor)
    }

    fn checkpoint(
        &self,
        turn_id: &str,
        waiting_version: i64,
    ) -> Result<Option<StoredApprovalCheckpoint>, RuntimeApprovalStoreError> {
        self.backend()?.checkpoint(turn_id, waiting_version)
    }

    fn commit_waiting(
        &self,
        change: DurableTurnTransition<'_>,
        model_step: u32,
        sealed_json: &str,
        approval: Option<NewApprovalRequest<'_>>,
    ) -> Result<(), RuntimeApprovalStoreError> {
        self.backend()?
            .commit_waiting(change, model_step, sealed_json, approval)
    }

    fn consume_checkpoint(
        &self,
        change: DurableTurnTransition<'_>,
        checkpoint: &StoredApprovalCheckpoint,
        approval: Option<(ApprovalBindingRecord<'_>, u64)>,
    ) -> Result<(), RuntimeApprovalStoreError> {
        self.backend()?
            .consume_checkpoint(change, checkpoint, approval)
    }

    fn close_checkpoint(
        &self,
        change: DurableTurnTransition<'_>,
        checkpoint: &StoredApprovalCheckpoint,
        binding: ApprovalBindingRecord<'_>,
        disposition: LinkedApprovalState,
        promotion: Option<DurableTurnTransition<'_>>,
    ) -> Result<(), RuntimeApprovalStoreError> {
        self.backend()?
            .close_checkpoint(change, checkpoint, binding, disposition, promotion)
    }

    fn replay_renewal(
        &self,
        command: &ApprovalRenewalCommand<'_>,
    ) -> Result<Option<ApprovalRenewalReceipt>, RuntimeApprovalStoreError> {
        self.backend()?.replay_renewal(command)
    }

    fn renewable_checkpoint(
        &self,
        command: &ApprovalRenewalCommand<'_>,
    ) -> Result<Option<StoredApprovalCheckpoint>, RuntimeApprovalStoreError> {
        self.backend()?.renewable_checkpoint(command)
    }

    fn renew_checkpoint(
        &self,
        command: &ApprovalRenewalCommand<'_>,
        change: DurableTurnTransition<'_>,
        previous: &StoredApprovalCheckpoint,
        sealed_json: &str,
        approval: NewApprovalRequest<'_>,
    ) -> Result<(), RuntimeApprovalStoreError> {
        self.backend()?
            .renew_checkpoint(command, change, previous, sealed_json, approval)
    }

    fn after_checkpoint_transition(
        &self,
        session_id: &str,
        snapshot_id: &str,
        schema: &str,
    ) -> Result<(), RuntimeApprovalStoreError> {
        self.backend()?
            .after_checkpoint_transition(session_id, snapshot_id, schema)
    }

    fn read_ready(&self) -> Result<Vec<ReadyApproval>, RuntimeApprovalStoreError> {
        self.backend()?.read_ready()
    }

    fn suspend_checkpoint(
        &self,
        change: DurableTurnTransition<'_>,
        checkpoint: &StoredApprovalCheckpoint,
    ) -> Result<(), RuntimeApprovalStoreError> {
        self.backend()?.suspend_checkpoint(change, checkpoint)
    }

    fn renewal_candidates(
        &self,
        after: Option<&str>,
        verify: &mut VerifyRenewalCandidate<'_>,
    ) -> Result<ApprovalRenewalPage, RuntimeApprovalStoreError> {
        self.backend()?.renewal_candidates(after, verify)
    }
}

pub(crate) struct RuntimeApprovalPlugin;

impl Plugin for RuntimeApprovalPlugin {
    type Config = Arc<dyn RuntimeApprovalStore>;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        RuntimeApprovalService::NAME
    }

    fn prepare(&self, backend: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(backend)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: ApplyContext,
        backend: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        context.provide(Arc::new(RuntimeApprovalService {
            backend: backend.clone(),
            cancellation: context.cancellation(),
        }))?;
        Ok(())
    }
}
