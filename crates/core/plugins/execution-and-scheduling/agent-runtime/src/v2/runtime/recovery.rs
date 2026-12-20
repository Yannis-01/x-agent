//! 只有注册了宿主恢复服务的 Runtime 需要持久化执行边界。
use super::*;
use cordis_plugin_sdk::PluginRunContext;
use core_runtime_services::event_scopes::EventScopesService;
use core_runtime_services::http_server::RequestPrincipal;

/// Provenance of an already authenticated write. Never expose this via a body
/// or use its digest as a bearer credential.
#[derive(Clone, PartialEq, Eq)]
pub struct DeviceAdmission {
    pub owner: String,
    pub digest: String,
}
tokio::task_local! {static ADMISSION: Option<DeviceAdmission>;}
pub fn device_admission() -> Option<DeviceAdmission> {
    ADMISSION.try_with(Clone::clone).ok().flatten()
}
pub async fn with_device_admission<F: std::future::Future>(
    device: Option<DeviceAdmission>,
    future: F,
) -> F::Output {
    ADMISSION.scope(device, future).await
}

fn with_api<T>(
    ctx: &PluginRunContext,
    f: impl FnOnce(&dyn AgentRecoveryApi) -> Result<T, RecoveryError>,
) -> Result<Option<T>, AgentError> {
    let Ok(port) = ctx.get::<AgentRecoveryService>() else {
        return Ok(None);
    };
    port.call(|s, _| f(s.api.as_ref()))
        .map_err(|_| AgentError::SessionUnavailable)?
        .map(Some)
        .map_err(|_| AgentError::SessionUnavailable)
}

pub(super) fn admit(
    ctx: &PluginRunContext,
    request: RunAgentRequest,
    sub: &SubmissionId,
    muted: bool,
    claim: Option<&RecoveryKey>,
) -> Result<(), AgentError> {
    let workspace = ctx
        .get::<EventScopesService>()
        .ok()
        .and_then(|s| {
            s.call(|service, _| service.0.session(request.session_id.as_str()))
                .ok()
                .flatten()
        })
        .and_then(|binding| binding.origin().workspace.clone());
    let resumable = request.agent_options.parent_agent_id.is_none()
        && request.agent_options.agent_kind.is_none()
        && match (
            muted,
            core_runtime_services::llm::model_route_principal(),
            device_admission(),
        ) {
            (false, Some(RequestPrincipal::Launcher), None) | (true, None, None) => true,
            (false, Some(RequestPrincipal::Device { owner_id }), Some(device)) => {
                owner_id == "local-user" && device.owner == owner_id
            }
            _ => false,
        };
    let result = with_api(ctx, |api| {
        session_state_contracts::with_queue_admission(muted, || {
            api.admit(&request, sub, workspace.as_deref(), resumable, claim)
        })
    })?;
    if claim.is_some() && result.is_none() {
        return Err(AgentError::SessionUnavailable);
    }
    Ok(())
}

pub(crate) fn checkpoint(
    ctx: &PluginRunContext,
    session: &SessionId,
    sub: &SubmissionId,
    run: Option<&RunId>,
    phase: RecoveryPhase,
) -> Result<(), AgentError> {
    with_api(ctx, |api| {
        if let Some(key) = api.owned(session, sub)? {
            let receipt = api.apply(RecoveryOperation::Checkpoint {
                key,
                phase,
                run_id: run.cloned(),
            })?;
            if receipt.phase != phase {
                return Err(RecoveryError::UnsafeResume);
            }
        }
        Ok(())
    })?;
    Ok(())
}

pub(crate) fn tool(
    ctx: &PluginRunContext,
    input: &LoopInput,
    call: &str,
    evidence: ToolEvidence,
) -> Result<(), AgentError> {
    with_api(ctx, |api| {
        if let Some(key) = api.owned(&input.session_id, &input.submission_id)? {
            api.apply(RecoveryOperation::Reconcile {
                key,
                run_id: input.run_id.clone(),
                call_id: call.to_owned(),
                evidence,
            })?;
        }
        Ok(())
    })?;
    Ok(())
}

pub(crate) fn attempt(
    ctx: &PluginRunContext,
    input: &LoopInput,
) -> Result<Option<u64>, AgentError> {
    Ok(with_api(ctx, |api| {
        api.owned(&input.session_id, &input.submission_id)
    })?
    .flatten()
    .map(|key| key.attempt))
}

pub(crate) enum ModelPermit {
    Dispatch,
    Suspended,
    Cancelled,
}

/// The async wait never holds an API lease, database transaction or instance
/// mutex. A withdrawn handoff returns this same task to dispatch.
pub(crate) async fn model_permit(
    ctx: &PluginRunContext,
    input: &LoopInput,
    attempt: Option<u64>,
) -> Result<ModelPermit, AgentError> {
    use core_runtime_services::recovery::{TurnBoundary, with_turn_boundary};
    let Some(expected) = attempt else {
        return Ok(ModelPermit::Dispatch);
    };
    loop {
        let cancelled = input.cancellation.is_cancelled();
        let phase = with_turn_boundary(TurnBoundary::Dispatch, || {
            with_api(ctx, |api| {
                let key = api
                    .owned(&input.session_id, &input.submission_id)?
                    .filter(|k| k.attempt == expected)
                    .ok_or(RecoveryError::StaleAttempt)?;
                let receipt = api.apply(RecoveryOperation::Checkpoint {
                    key,
                    run_id: Some(input.run_id.clone()),
                    phase: if cancelled {
                        RecoveryPhase::Cancelled
                    } else {
                        RecoveryPhase::Running
                    },
                })?;
                Ok(receipt.phase)
            })
        })?
        .ok_or(AgentError::SessionUnavailable)?;
        match phase {
            RecoveryPhase::Running if !cancelled => return Ok(ModelPermit::Dispatch),
            RecoveryPhase::Queued => return Ok(ModelPermit::Suspended),
            RecoveryPhase::Cancelled => return Ok(ModelPermit::Cancelled),
            RecoveryPhase::Waiting => {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await
            }
            _ => return Err(AgentError::SessionUnavailable),
        }
    }
}

pub(crate) fn approval_transition(
    plugin: &PluginRunContext,
    expected: &RecoveryKey,
    run: &RunId,
    boundary: core_runtime_services::recovery::TurnBoundary,
) -> core_runtime_services::recovery::ApprovalStatus {
    use core_runtime_services::recovery::{ApprovalStatus, TurnBoundary, with_turn_boundary};
    let phase = if matches!(boundary, TurnBoundary::AwaitApproval { .. }) {
        RecoveryPhase::Waiting
    } else {
        RecoveryPhase::Running
    };
    let result = with_turn_boundary(boundary, || {
        with_api(plugin, |api| {
            let receipt = api.apply(RecoveryOperation::Checkpoint {
                key: expected.clone(),
                run_id: Some(run.clone()),
                phase,
            })?;
            Ok(receipt.phase)
        })
    });
    match result {
        Ok(Some(RecoveryPhase::Waiting)) => ApprovalStatus::Pending,
        Ok(Some(RecoveryPhase::Running)) => ApprovalStatus::Resolved,
        Ok(Some(RecoveryPhase::Queued)) => ApprovalStatus::Transferred,
        _ => ApprovalStatus::Invalid,
    }
}
