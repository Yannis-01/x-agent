//! 对账只读取受控产物，确认已发生的写入后释放持久执行槽。

use super::effect::{EffectEvidence, EffectKey};
use crate::{ServerState, observability::turn_metrics, persistence::durable_write};
use agent_runtime_contracts::{EffectLedgerError, ReconciliationRoute};
use core_contracts::{TurnId, TurnState};

pub(super) fn settle_confirmed_effects<D: EffectEvidence + ?Sized>(
    state: &ServerState,
    driver: &D,
) {
    settle(state, driver, false);
}

pub(super) fn settle_historical_effects<D: EffectEvidence + ?Sized>(
    state: &ServerState,
    driver: &D,
) {
    settle(state, driver, true);
}

fn settle<D: EffectEvidence + ?Sized>(state: &ServerState, driver: &D, historical: bool) {
    let Some(ledger) = state.effect_ledger() else {
        return;
    };
    let descriptor = driver.descriptor();
    let target = descriptor.target();
    let route = match (historical, target) {
        (true, Some(target)) => ReconciliationRoute::Historical(target),
        (true, None) => return,
        (false, target) => ReconciliationRoute::Current(target),
    };
    let candidates = ledger.reconcile_candidates(
        descriptor.kind,
        descriptor.plugin_id,
        descriptor.plugin_version,
        target,
    );
    let Ok(candidates) = candidates else {
        tracing::warn!(
            reason = "effect_reconciliation_scan_failed",
            plugin = descriptor.plugin_id,
            "effect reconciliation deferred"
        );
        return;
    };
    for candidate in candidates {
        // 缺失或无法验证的产物保留 OutcomeUnknown，不能用文件名猜测结果。
        let key = EffectKey {
            invocation_id: &candidate.invocation_id,
            request_digest: &candidate.request_digest,
        };
        let reference = match driver.verify_effect(key) {
            Ok(Some(reference)) => reference,
            Ok(None) => continue,
            Err(_) => {
                tracing::warn!(turn_id = %candidate.turn_id, reason = "effect_reconciliation_proof_unavailable", "effect reconciliation deferred");
                continue;
            }
        };
        let Ok(mut app) = state.lock_app() else {
            tracing::warn!(
                reason = "effect_reconciliation_app_unavailable",
                "effect reconciliation deferred"
            );
            return;
        };
        let recorded = app.transition_turn_with(
            &TurnId::from(candidate.turn_id.as_str()),
            candidate.state_version,
            TurnState::Failed,
            |transition, promotion| {
                ledger
                    .reconcile(
                        durable_write(transition),
                        promotion.map(durable_write),
                        &candidate,
                        route,
                        reference.as_str(),
                    )
                    .map_err(ReconciliationError::from)
            },
        );
        match recorded {
            Ok(turn) => turn_metrics::record_terminal(turn.state),
            Err(error) => {
                let error_type = match error {
                    ReconciliationError::Application(_) => "application",
                    ReconciliationError::Ledger(_) => "ledger",
                };
                tracing::warn!(
                    turn_id = %candidate.turn_id,
                    "error.type" = error_type,
                    reason = "effect_reconciliation_commit_failed",
                    "effect reconciliation deferred"
                )
            }
        }
    }
}

#[derive(Debug, thiserror::Error)]
enum ReconciliationError {
    #[error("application rejected effect reconciliation: {0:?}")]
    Application(crate::mock_runtime::application::AppError),
    #[error("effect ledger rejected reconciliation: {0}")]
    Ledger(#[from] EffectLedgerError),
}

impl From<crate::mock_runtime::application::AppError> for ReconciliationError {
    fn from(error: crate::mock_runtime::application::AppError) -> Self {
        Self::Application(error)
    }
}
