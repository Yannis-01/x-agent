//! 副作用账本服务绑定到当前 Cordis 代次。

use agent_contracts::{
    ApprovalBindingRecord, DurableTurnTransition, EffectLedger, EffectLedgerError, EffectReplay,
    ExternalInvocationIntent, ExternalInvocationKind, ExternalInvocationTarget,
    InvocationAdmission, ReconciliationCandidate, ReconciliationPackage, ReconciliationRoute,
};
use cordis_kernel::{
    ApplyContext, GenerationCancellation, InjectSpec, Plugin, ResourceError, Service,
};
use std::{convert::Infallible, sync::Arc};

pub(crate) struct EffectLedgerService {
    backend: Arc<dyn EffectLedger>,
    cancellation: GenerationCancellation,
}

impl Service for EffectLedgerService {
    const NAME: &'static str = "codeagent.effects.ledger";
}

impl EffectLedgerService {
    fn backend(&self) -> Result<&dyn EffectLedger, EffectLedgerError> {
        if self.cancellation.is_cancelled() {
            return Err(EffectLedgerError::Unavailable);
        }
        // 已进入同步事务的工作由后端提交或回滚。旧代次不再接纳新事务。
        Ok(self.backend.as_ref())
    }
}

impl EffectLedger for EffectLedgerService {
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

pub(crate) struct EffectLedgerPlugin;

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
        context: ApplyContext,
        backend: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        context.provide(Arc::new(EffectLedgerService {
            backend: backend.clone(),
            cancellation: context.cancellation(),
        }))?;
        Ok(())
    }
}
