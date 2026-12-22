//! One accepted business effect is processed inside a Cordis-owned callback.
use super::{PermissionApproval, check_permission_approval_plan::check_permission_approval_plan};
use crate::contracts::permission_approval::*;
use futures_util::FutureExt;
use std::{panic::AssertUnwindSafe, sync::Arc};

pub(crate) type MakeSignal = Arc<dyn Fn(u64) -> EffectSignal + Send + Sync>;

pub(crate) async fn process(
    permission_approval: &PermissionApproval,
    id: String,
    make_signal: MakeSignal,
) -> Result<(), ApprovalError> {
    let Some(claim) = ({
        let _commit = permission_approval.committing();
        permission_approval.project(permission_approval.store.claim_effect(id).await?)?
    }) else {
        return Ok(());
    };
    let signal = make_signal(claim.deadline_mono);
    let outcome = AssertUnwindSafe(async {
        if signal.is_cancelled() {
            agent_telemetry::event!(
                Error,
                "approval_always_allow_effect_failed",
                approval_id = &claim.request_id,
            );
            tracing::error!(
                target: crate::LOG_TARGET,
                request_id = %claim.request_id,
                "error.type" = "effect_cancelled_before_apply",
                "approval_always_allow_effect_failed"
            );
            return EffectApplyOutcome::NotApplied("effect cancelled before applying".into());
        }
        let handler = match permission_approval
            .handlers
            .get_permission_approval_handler(&claim.plan.handler_id)
            .await
        {
            Ok(handler) if check_permission_approval_plan(handler.as_ref(), &claim.plan) => handler,
            _ => {
                agent_telemetry::event!(
                    Error,
                    "approval_always_allow_effect_failed",
                    approval_id = &claim.request_id,
                );
                tracing::error!(
                    target: crate::LOG_TARGET,
                    request_id = %claim.request_id,
                    handler_id = crate::diagnostic_id(claim.plan.handler_id.as_str()),
                    "error.type" = "effect_handler_unavailable",
                    "approval_always_allow_effect_failed"
                );
                return EffectApplyOutcome::NotApplied(
                    "current handler cannot process the frozen plan".into(),
                );
            }
        };
        match handler
            .apply(claim.effect_id.clone(), &claim.plan, signal)
            .await
        {
            Ok(result) => result,
            Err(error) => {
                agent_telemetry::event!(
                    Error,
                    "approval_always_allow_effect_failed",
                    approval_id = &claim.request_id,
                );
                tracing::error!(
                    target: crate::LOG_TARGET,
                    request_id = %claim.request_id,
                    "error.type" = "effect_apply_failed",
                    "approval_always_allow_effect_failed"
                );
                EffectApplyOutcome::OutcomeUnknown(error.to_string())
            }
        }
    })
    .catch_unwind()
    .await
    .unwrap_or_else(|_| {
        agent_telemetry::event!(
            Error,
            "approval_always_allow_effect_failed",
            approval_id = &claim.request_id,
        );
        tracing::error!(
            target: crate::LOG_TARGET,
            request_id = %claim.request_id,
            "error.type" = "effect_handler_panicked",
            "approval_always_allow_effect_failed"
        );
        EffectApplyOutcome::OutcomeUnknown("effect handler panicked after admission".into())
    });
    let _commit = permission_approval.committing();
    permission_approval.project(
        permission_approval
            .store
            .complete_effect(claim, outcome)
            .await?,
    )?;
    Ok(())
}
