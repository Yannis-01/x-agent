use authorization_and_approval_contracts::{
    ApprovalBindingRecord, ApprovalRenewalCommand, ApprovalRenewalPage, ApprovalRenewalReceipt,
    LinkedApprovalState, NewApprovalRequest, PendingRuntimeApproval, PolicyEvaluationAudit,
    ReadyApproval, RuntimeApprovalActor, RuntimeApprovalBinding, RuntimeApprovalDecision,
    RuntimeApprovalStore, RuntimeApprovalStoreError, StoredApprovalCheckpoint,
    VerifyRenewalCandidate,
};
use core_contracts::DurableTurnTransition;

use authorization_and_approval_contracts::services::RuntimeApprovalService;

use cordis_plugin_sdk::{GenerationCancellation, InjectSpec, Plugin, PluginRunContext, Service};
use core_runtime_services::http_server::HttpServerService;

use std::{convert::Infallible, io, sync::Arc};

struct ManagedRuntimeApproval {
    backend: Arc<dyn RuntimeApprovalStore>,
    cancellation: GenerationCancellation,
}

impl ManagedRuntimeApproval {
    fn backend(&self) -> Result<&dyn RuntimeApprovalStore, RuntimeApprovalStoreError> {
        if self.cancellation.is_cancelled() {
            return Err(RuntimeApprovalStoreError::Unavailable);
        }
        // 已接纳的同步事务由后端自行提交或回滚。退役后拒绝新读取与写入。
        Ok(self.backend.as_ref())
    }
}

impl RuntimeApprovalStore for ManagedRuntimeApproval {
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

pub struct RuntimeApprovalPlugin;

impl Plugin for RuntimeApprovalPlugin {
    type Config = Arc<dyn RuntimeApprovalStore>;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        RuntimeApprovalService::NAME
    }

    fn prepare(&self, backend: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(backend)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        // 策略服务在宿主关键服务阶段发布，HTTP 服务在组合根装配前发布；二者都只在
        // apply 时解析一次。把它们声明为可选依赖，晚于本插件发布时会触发重启并重新
        // 登记路由，缺席时只发布审批服务。
        InjectSpec::none()
            .optional::<authorization_and_approval_contracts::PolicyService>()
            .optional::<HttpServerService>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        backend: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let service = Arc::new(RuntimeApprovalService::new(Arc::new(
            ManagedRuntimeApproval {
                backend: backend.clone(),
                cancellation: context.cancellation(),
            },
        )));
        context.provide(service.clone()).map_err(io::Error::other)?;
        // 路由随当前代次登记；HTTP 服务缺席时只发布服务，登记失败则阻止激活。
        if let Ok(http) = context.service_snapshot::<HttpServerService>() {
            let registrar = http.registrar_for(&context).map_err(io::Error::other)?;
            crate::http::register(
                &context,
                &registrar,
                crate::http::plugin_backend(context.context().clone(), service),
            )?;
        }
        Ok(())
    }
}
