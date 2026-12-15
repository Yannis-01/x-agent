//! 将可信账本后端发布为 `EffectLedgerService`，并绑定当前 Cordis 代次。

use agent_runtime_contracts::{
    EffectLedger, EffectLedgerError, EffectReplay, ExternalInvocationIntent,
    ExternalInvocationKind, ExternalInvocationTarget, InvocationAdmission, ReconciliationCandidate,
    ReconciliationPackage, ReconciliationRoute,
};
use authorization_and_approval_contracts::ApprovalBindingRecord;
use context_management_contracts::services::EffectLedgerService;
use cordis_plugin_sdk::{
    GenerationCancellation, InjectSpec, Plugin, PluginRunContext, ResourceError, Service,
};
use core_contracts::DurableTurnTransition;
use std::{convert::Infallible, sync::Arc};

/// 代次感知的账本：插件退役后拒绝新的派发与对账。
struct ManagedEffectLedger {
    backend: Arc<dyn EffectLedger>,
    cancellation: GenerationCancellation,
}

impl ManagedEffectLedger {
    fn ensure_active(&self) -> Result<(), EffectLedgerError> {
        if self.cancellation.is_cancelled() {
            Err(EffectLedgerError::Unavailable)
        } else {
            Ok(())
        }
    }
}

impl EffectLedger for ManagedEffectLedger {
    fn ensure_available(&self) -> Result<(), EffectLedgerError> {
        self.ensure_active()?;
        self.backend.ensure_available()
    }

    fn admit(
        &self,
        intent: ExternalInvocationIntent<'_>,
        target: Option<ExternalInvocationTarget<'_>>,
        approval: &ApprovalBindingRecord<'_>,
        now: u64,
    ) -> Result<InvocationAdmission, EffectLedgerError> {
        self.ensure_active()?;
        self.backend.admit(intent, target, approval, now)
    }

    fn replay(
        &self,
        intent: ExternalInvocationIntent<'_>,
        target: Option<ExternalInvocationTarget<'_>>,
    ) -> Result<EffectReplay, EffectLedgerError> {
        self.ensure_active()?;
        self.backend.replay(intent, target)
    }

    fn mark_unpublished(
        &self,
        intent: ExternalInvocationIntent<'_>,
        target: Option<ExternalInvocationTarget<'_>>,
    ) -> Result<(), EffectLedgerError> {
        self.ensure_active()?;
        self.backend.mark_unpublished(intent, target)
    }

    fn confirm(
        &self,
        intent: ExternalInvocationIntent<'_>,
        target: Option<ExternalInvocationTarget<'_>>,
        reference: &str,
    ) -> Result<(), EffectLedgerError> {
        self.ensure_active()?;
        self.backend.confirm(intent, target, reference)
    }

    fn reconcile_candidates(
        &self,
        kind: ExternalInvocationKind,
        plugin_id: &str,
        version: &str,
        target: Option<ExternalInvocationTarget<'_>>,
    ) -> Result<Vec<ReconciliationCandidate>, EffectLedgerError> {
        self.ensure_active()?;
        self.backend
            .reconcile_candidates(kind, plugin_id, version, target)
    }

    fn reconcile_packages(
        &self,
        kind: ExternalInvocationKind,
        capability: &str,
        action: &str,
    ) -> Result<Vec<ReconciliationPackage>, EffectLedgerError> {
        self.ensure_active()?;
        self.backend.reconcile_packages(kind, capability, action)
    }

    fn reconcile(
        &self,
        transition: DurableTurnTransition<'_>,
        promotion: Option<DurableTurnTransition<'_>>,
        candidate: &ReconciliationCandidate,
        route: ReconciliationRoute<'_>,
        reference: &str,
    ) -> Result<(), EffectLedgerError> {
        self.ensure_active()?;
        self.backend
            .reconcile(transition, promotion, candidate, route, reference)
    }
}

/// 副作用账本插件：把可信账本后端发布为 `EffectLedgerService`。
pub struct EffectLedgerPlugin;

impl Plugin for EffectLedgerPlugin {
    type Config = Arc<dyn EffectLedger>;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        <EffectLedgerService as Service>::NAME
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
        let ledger: Arc<dyn EffectLedger> = Arc::new(ManagedEffectLedger {
            backend: backend.clone(),
            cancellation: context.cancellation(),
        });
        context.provide(Arc::new(EffectLedgerService::new(ledger)))?;
        Ok(())
    }
}
