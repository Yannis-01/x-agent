use agent_runtime_contracts::{
    EffectLedger, EffectLedgerError, EffectReplay, ExternalInvocationIntent,
    ExternalInvocationKind, ExternalInvocationTarget, InvocationAdmission, ReconciliationCandidate,
    ReconciliationPackage, ReconciliationRoute,
};
use authorization_and_approval_contracts::ApprovalBindingRecord;
use core_contracts::DurableTurnTransition;

use context_management_contracts::services::EffectLedgerService;

use cordis_plugin_sdk::{
    GenerationCancellation, InjectSpec, Plugin, PluginRunContext, ResourceError, Service,
};

use std::{convert::Infallible, sync::Arc};

struct ManagedEffectLedger {
    backend: Arc<dyn EffectLedger>,
    cancellation: GenerationCancellation,
}

impl ManagedEffectLedger {
    fn backend(&self) -> Result<&dyn EffectLedger, EffectLedgerError> {
        if self.cancellation.is_cancelled() {
            return Err(EffectLedgerError::Unavailable);
        }
        // 已进入同步事务的工作由后端提交或回滚。旧代次不再接纳新事务。
        Ok(self.backend.as_ref())
    }
}

impl EffectLedger for ManagedEffectLedger {
    fn ensure_available(&self) -> Result<(), EffectLedgerError> {
        self.backend()?.ensure_available()
    }

    fn admit(
        &self,
        intent: ExternalInvocationIntent<'_>,
        target: Option<ExternalInvocationTarget<'_>>,
        approval: &ApprovalBindingRecord<'_>,
        now: u64,
    ) -> Result<InvocationAdmission, EffectLedgerError> {
        self.backend()?.admit(intent, target, approval, now)
    }

    fn replay(
        &self,
        intent: ExternalInvocationIntent<'_>,
        target: Option<ExternalInvocationTarget<'_>>,
    ) -> Result<EffectReplay, EffectLedgerError> {
        self.backend()?.replay(intent, target)
    }

    fn mark_unpublished(
        &self,
        intent: ExternalInvocationIntent<'_>,
        target: Option<ExternalInvocationTarget<'_>>,
    ) -> Result<(), EffectLedgerError> {
        self.backend()?.mark_unpublished(intent, target)
    }

    fn confirm(
        &self,
        intent: ExternalInvocationIntent<'_>,
        target: Option<ExternalInvocationTarget<'_>>,
        reference: &str,
    ) -> Result<(), EffectLedgerError> {
        self.backend()?.confirm(intent, target, reference)
    }

    fn reconcile_candidates(
        &self,
        kind: ExternalInvocationKind,
        plugin_id: &str,
        version: &str,
        target: Option<ExternalInvocationTarget<'_>>,
    ) -> Result<Vec<ReconciliationCandidate>, EffectLedgerError> {
        self.backend()?
            .reconcile_candidates(kind, plugin_id, version, target)
    }

    fn reconcile_packages(
        &self,
        kind: ExternalInvocationKind,
        capability: &str,
        action: &str,
    ) -> Result<Vec<ReconciliationPackage>, EffectLedgerError> {
        self.backend()?.reconcile_packages(kind, capability, action)
    }

    fn reconcile(
        &self,
        transition: DurableTurnTransition<'_>,
        promotion: Option<DurableTurnTransition<'_>>,
        candidate: &ReconciliationCandidate,
        route: ReconciliationRoute<'_>,
        reference: &str,
    ) -> Result<(), EffectLedgerError> {
        self.backend()?
            .reconcile(transition, promotion, candidate, route, reference)
    }
}

pub struct EffectLedgerPlugin;

impl Plugin for EffectLedgerPlugin {
    type Config = Arc<dyn EffectLedger>;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        EffectLedgerService::NAME
    }

    fn prepare(&self, backend: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(backend)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        backend: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        context.provide(Arc::new(EffectLedgerService::new(Arc::new(
            ManagedEffectLedger {
                backend: backend.clone(),
                cancellation: context.cancellation(),
            },
        ))))?;
        Ok(())
    }
}
