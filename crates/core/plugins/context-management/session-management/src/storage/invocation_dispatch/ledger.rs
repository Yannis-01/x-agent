//! 将可信账本契约映射到原 FULL 派发及对账事务。

use super::*;
use agent_runtime_contracts::{
    EffectLedger, EffectLedgerError, EffectReplay, ReconciliationPackage, ReconciliationRoute,
};
use core_contracts::DurableTurnTransition;

impl EffectLedger for SqliteStore {
    fn ensure_available(&self) -> Result<(), EffectLedgerError> {
        if self.runtime_fault().is_some() {
            return Err(EffectLedgerError::Unavailable);
        }
        Ok(())
    }

    fn admit(
        &self,
        intent: ExternalInvocationIntent<'_>,
        target: Option<ExternalInvocationTarget<'_>>,
        approval: &ApprovalBindingRecord<'_>,
        now: u64,
    ) -> Result<InvocationAdmission, EffectLedgerError> {
        self.record_authorized_external_with(intent, approval, now, target)
            .map_err(category)
    }

    fn replay(
        &self,
        intent: ExternalInvocationIntent<'_>,
        target: Option<ExternalInvocationTarget<'_>>,
    ) -> Result<EffectReplay, EffectLedgerError> {
        let unpublished = match target {
            Some(target) => self.targeted_external_invocation_not_published(intent, target),
            None => self.external_invocation_not_published(intent),
        }
        .map_err(category)?;
        if unpublished {
            return Ok(EffectReplay::NotPublished);
        }
        let result = self
            .confirmed_external_result_with(intent, target)
            .map_err(category)?;
        Ok(match result {
            Some(reference) => EffectReplay::Confirmed(reference),
            None => EffectReplay::Unconfirmed,
        })
    }

    fn mark_unpublished(
        &self,
        intent: ExternalInvocationIntent<'_>,
        target: Option<ExternalInvocationTarget<'_>>,
    ) -> Result<(), EffectLedgerError> {
        match target {
            Some(target) => self.record_targeted_unpublished_invocation(intent, target),
            None => self.record_unpublished_invocation(intent),
        }
        .map_err(category)
    }

    fn confirm(
        &self,
        intent: ExternalInvocationIntent<'_>,
        target: Option<ExternalInvocationTarget<'_>>,
        reference: &str,
    ) -> Result<(), EffectLedgerError> {
        match target {
            Some(target) => self.record_confirmed_targeted_invocation(intent, target, reference),
            None => self.record_confirmed_invocation(intent, reference),
        }
        .map(|_| ())
        .map_err(category)
    }

    fn reconcile_candidates(
        &self,
        kind: ExternalInvocationKind,
        plugin_id: &str,
        version: &str,
        target: Option<ExternalInvocationTarget<'_>>,
    ) -> Result<Vec<ReconciliationCandidate>, EffectLedgerError> {
        match target {
            Some(target) => {
                self.reconcilable_targeted_external_invocations(kind, plugin_id, version, target)
            }
            None => self.reconcilable_external_invocations(kind, plugin_id, version),
        }
        .map_err(category)
    }

    fn reconcile_packages(
        &self,
        kind: ExternalInvocationKind,
        capability: &str,
        action: &str,
    ) -> Result<Vec<ReconciliationPackage>, EffectLedgerError> {
        self.reconcilable_target_packages(kind, capability, action)
            .map(|packages| {
                packages
                    .into_iter()
                    .map(|(plugin_id, version, digest)| ReconciliationPackage {
                        plugin_id,
                        version,
                        digest,
                    })
                    .collect()
            })
            .map_err(category)
    }

    fn reconcile(
        &self,
        transition: DurableTurnTransition<'_>,
        promotion: Option<DurableTurnTransition<'_>>,
        candidate: &ReconciliationCandidate,
        route: ReconciliationRoute<'_>,
        reference: &str,
    ) -> Result<(), EffectLedgerError> {
        let change = transition.into();
        let promotion = promotion.map(Into::into);
        match route {
            ReconciliationRoute::Historical(target) => self.commit_reconciled_historical_artifact(
                change, promotion, candidate, target, reference,
            ),
            ReconciliationRoute::Current(Some(target)) => self
                .commit_reconciled_targeted_invocation(
                    change, promotion, candidate, target, reference,
                ),
            ReconciliationRoute::Current(None) => {
                self.commit_reconciled_external_invocation(change, promotion, candidate, reference)
            }
        }
        .map_err(category)
    }
}

fn category(error: StorageError) -> EffectLedgerError {
    match error {
        StorageError::TurnConflict | StorageError::DuplicateIdempotency => {
            EffectLedgerError::Conflict
        }
        _ => EffectLedgerError::Unavailable,
    }
}
