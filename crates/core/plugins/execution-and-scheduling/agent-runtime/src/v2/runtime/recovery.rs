//! 只有注册了宿主恢复服务的 Runtime 需要持久化执行边界。
use super::*;
use cordis_plugin_sdk::PluginRunContext;
use core_runtime_services::event_scopes::EventScopesService;
use core_runtime_services::http_server::RequestPrincipal;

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
    let resumable = !muted
        && request.agent_options.parent_agent_id.is_none()
        && request.agent_options.agent_kind.is_none()
        && matches!(
            core_runtime_services::llm::model_route_principal(),
            Some(RequestPrincipal::Launcher)
        );
    let result = with_api(ctx, |api| {
        api.admit(&request, sub, workspace.as_deref(), resumable, claim)
    })?;
    if claim.is_some() && result.is_none() {
        return Err(AgentError::SessionUnavailable);
    }
    Ok(())
}

pub(super) fn checkpoint(
    ctx: &PluginRunContext,
    session: &SessionId,
    sub: &SubmissionId,
    run: Option<&RunId>,
    phase: RecoveryPhase,
) -> Result<(), AgentError> {
    with_api(ctx, |api| {
        if let Some(key) = api.owned(session, sub)? {
            api.apply(RecoveryOperation::Checkpoint {
                key,
                phase,
                run_id: run.cloned(),
            })?;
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
