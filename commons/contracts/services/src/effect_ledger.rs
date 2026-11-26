use agent_contracts::{
    ApprovalBindingRecord, DurableTurnTransition, EffectLedger, EffectLedgerError, EffectReplay,
    ExternalInvocationIntent, ExternalInvocationKind, ExternalInvocationTarget,
    InvocationAdmission, ReconciliationCandidate, ReconciliationPackage, ReconciliationRoute,
};

use std::sync::Arc;

use cordis_kernel::Service;

pub struct EffectLedgerService(Arc<dyn EffectLedger>);

impl EffectLedgerService {
    pub fn new(backend: Arc<dyn EffectLedger>) -> Self {
        Self(backend)
    }
}

impl Service for EffectLedgerService {
    const NAME: &'static str = "codeagent.effects.ledger";
}

impl EffectLedger for EffectLedgerService {
    fn ensure_available(&self) -> Result<(), EffectLedgerError> {
        self.0.ensure_available()
    }
    fn admit(
        &self,
        intent: ExternalInvocationIntent<'_>,
        target: Option<ExternalInvocationTarget<'_>>,
        approval: &ApprovalBindingRecord<'_>,
        now: u64,
    ) -> Result<InvocationAdmission, EffectLedgerError> {
        self.0.admit(intent, target, approval, now)
    }
    fn replay(
        &self,
        intent: ExternalInvocationIntent<'_>,
        target: Option<ExternalInvocationTarget<'_>>,
    ) -> Result<EffectReplay, EffectLedgerError> {
        self.0.replay(intent, target)
    }
    fn mark_unpublished(
        &self,
        intent: ExternalInvocationIntent<'_>,
        target: Option<ExternalInvocationTarget<'_>>,
    ) -> Result<(), EffectLedgerError> {
        self.0.mark_unpublished(intent, target)
    }
    fn confirm(
        &self,
        intent: ExternalInvocationIntent<'_>,
        target: Option<ExternalInvocationTarget<'_>>,
        reference: &str,
    ) -> Result<(), EffectLedgerError> {
        self.0.confirm(intent, target, reference)
    }
    fn reconcile_candidates(
        &self,
        kind: ExternalInvocationKind,
        plugin_id: &str,
        version: &str,
        target: Option<ExternalInvocationTarget<'_>>,
    ) -> Result<Vec<ReconciliationCandidate>, EffectLedgerError> {
        self.0
            .reconcile_candidates(kind, plugin_id, version, target)
    }
    fn reconcile_packages(
        &self,
        kind: ExternalInvocationKind,
        capability: &str,
        action: &str,
    ) -> Result<Vec<ReconciliationPackage>, EffectLedgerError> {
        self.0.reconcile_packages(kind, capability, action)
    }
    fn reconcile(
        &self,
        transition: DurableTurnTransition<'_>,
        promotion: Option<DurableTurnTransition<'_>>,
        candidate: &ReconciliationCandidate,
        route: ReconciliationRoute<'_>,
        reference: &str,
    ) -> Result<(), EffectLedgerError> {
        self.0
            .reconcile(transition, promotion, candidate, route, reference)
    }
}
