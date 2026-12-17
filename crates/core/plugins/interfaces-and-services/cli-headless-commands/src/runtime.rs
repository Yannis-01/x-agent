//! Maps headless requests to the authoritative session and execution services.
use crate::{
    HeadlessAccepted, HeadlessOutcome, HeadlessRequest, PermissionMode as HeadlessPermissionMode,
};
use agent_runtime_contracts::execution_and_scheduling::{
    AgentError, AgentId, AgentOptions, ModelRef, Prompt, RunAgentRequest, SubmissionOutcome,
    ToolPolicy,
};
use agent_runtime_contracts::services::AgentRuntimeService;
use context_management_contracts::context::PermissionMode;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::{CreateSessionParams, SessionError};
use core_contracts::SessionId;
use core_runtime_services::http_server::RequestPrincipal;
use std::{collections::BTreeMap, io};
/// Submit and await a headless task without owning the host lifetime.
pub async fn run_prompt(
    runtime: &cordis_plugin_sdk::ServiceRef<AgentRuntimeService>,
    sessions: &cordis_plugin_sdk::ServiceRef<SessionService>,
    request: &HeadlessRequest,
) -> io::Result<HeadlessOutcome> {
    let accepted = submit_prompt(runtime, sessions, request, RequestPrincipal::Launcher).await?;
    wait_prompt(runtime, accepted).await
}

/// Return the authoritative acceptance receipt before waiting for execution.
pub async fn submit_prompt(
    runtime: &cordis_plugin_sdk::ServiceRef<AgentRuntimeService>,
    sessions: &cordis_plugin_sdk::ServiceRef<SessionService>,
    request: &HeadlessRequest,
    principal: RequestPrincipal,
) -> io::Result<HeadlessAccepted> {
    let session = create_prompt_session(sessions, request).await?;
    submit_in_session(runtime, session, request, principal).await
}

/// Create the session used by a headless prompt.
pub async fn create_prompt_session(
    sessions: &cordis_plugin_sdk::ServiceRef<SessionService>,
    request: &HeadlessRequest,
) -> io::Result<SessionId> {
    // Session identity and persistence belong to the session service.
    let session_params = session_params(request);
    let created = sessions
        .call_async(|service, _| async move { service.api.create_session(session_params).await })
        .await
        .map_err(|_| {
            io::Error::new(
                io::ErrorKind::NotConnected,
                "the session service is not available",
            )
        })?
        .map_err(|error: SessionError| {
            io::Error::other(format!("the session could not be created: {error:?}"))
        })?;
    Ok(created.context.session_id)
}

/// Submit a headless prompt in an already-created session.
pub async fn submit_in_session(
    runtime: &cordis_plugin_sdk::ServiceRef<AgentRuntimeService>,
    session: SessionId,
    request: &HeadlessRequest,
    principal: RequestPrincipal,
) -> io::Result<HeadlessAccepted> {
    let submission = submission(request, session.clone());
    let receipt = runtime
        .call_async(|service, _| async move {
            core_runtime_services::llm::with_model_route_principal(
                Some(principal),
                service.api.run_agent(submission),
            )
            .await
        })
        .await
        .map_err(|_| {
            io::Error::new(
                io::ErrorKind::NotConnected,
                "the agent runtime is not available",
            )
        })?
        .map_err(agent_error)?;
    Ok(HeadlessAccepted {
        session_id: session.to_string(),
        submission_id: receipt.submission_id.to_string(),
    })
}

/// Await an accepted task; dropping this wait does not cancel the submission.
pub async fn wait_prompt(
    runtime: &cordis_plugin_sdk::ServiceRef<AgentRuntimeService>,
    accepted: HeadlessAccepted,
) -> io::Result<HeadlessOutcome> {
    Ok(settle_prompt(runtime, accepted).await?.0)
}

/// Only clean, completed executions can be considered for private state retention.
pub async fn settle_prompt(
    runtime: &cordis_plugin_sdk::ServiceRef<AgentRuntimeService>,
    accepted: HeadlessAccepted,
) -> io::Result<(HeadlessOutcome, Option<String>)> {
    let session = SessionId::from(accepted.session_id);
    let report = runtime
        .call_async(|service, _| async move {
            service
                .api
                .wait_submission(&session, &accepted.submission_id.into())
                .await
        })
        .await
        .map_err(|_| {
            io::Error::new(
                io::ErrorKind::NotConnected,
                "the agent runtime is not available",
            )
        })?
        .map_err(agent_error)?;
    let completed = match &report.outcome {
        SubmissionOutcome::Executed(run)
            if run.safe_exit && run.errors.is_empty()
                && run.outcome == agent_runtime_contracts::execution_and_scheduling::LoopOutcome::Completed =>
            Some(run.run_id.to_string()),
        _ => None,
    };
    let outcome = match report.outcome {
        SubmissionOutcome::Executed(run) => match run.reply {
            Some(reply) if !reply.trim().is_empty() => HeadlessOutcome {
                reply: Some(reply),
                failure: None,
            },
            _ => failure(&format!(
                "the run ended as {:?} without a reply{}",
                run.outcome,
                run.errors
                    .first()
                    .map(|error| format!(": {error}"))
                    .unwrap_or_default()
            )),
        },
        SubmissionOutcome::CancelledBeforeStart => {
            failure("the run was cancelled before it started")
        }
        SubmissionOutcome::NotProcessed(reason) => {
            failure(&format!("the run was not processed: {reason:?}"))
        }
    };
    Ok((outcome, completed))
}

fn session_params(request: &HeadlessRequest) -> CreateSessionParams {
    CreateSessionParams {
        cwd: request.cwd.clone(),
        agent: request.agent.clone(),
        model: request
            .model
            .as_ref()
            .map(|(provider, model)| format!("{provider}/{model}")),
        permission_mode: request.permission_mode.map(permission_mode),
        params: session_params_map(request),
        ..Default::default()
    }
}

fn session_params_map(request: &HeadlessRequest) -> BTreeMap<String, serde_json::Value> {
    let mut params = BTreeMap::new();
    if let Some(mode) = request.permission_mode {
        params.insert(
            "permission_mode".to_owned(),
            // PANIC-SAFETY: PermissionMode serializes to a fieldless string variant.
            serde_json::to_value(permission_mode(mode)).expect("permission mode is a plain string"),
        );
    }
    if !request.additional_directories.is_empty() {
        params.insert(
            "additionalDirectories".to_owned(),
            serde_json::json!(request.additional_directories),
        );
    }
    params
}

fn permission_mode(mode: HeadlessPermissionMode) -> PermissionMode {
    match mode {
        HeadlessPermissionMode::AcceptEdits => PermissionMode::AcceptEdits,
        HeadlessPermissionMode::BypassPermissions => PermissionMode::BypassPermissions,
        HeadlessPermissionMode::Default => PermissionMode::Default,
        HeadlessPermissionMode::DontAsk => PermissionMode::DontAsk,
        HeadlessPermissionMode::Plan => PermissionMode::Plan,
        HeadlessPermissionMode::Auto => PermissionMode::Auto,
    }
}

/// Pass model, system prompt and tool policy through to the authoritative runtime.
fn submission(request: &HeadlessRequest, session: SessionId) -> RunAgentRequest {
    let options = agent_options(request, session.as_str());
    RunAgentRequest::new(session, Prompt::text(request.prompt.clone()), options)
}

fn agent_options(request: &HeadlessRequest, session: &str) -> AgentOptions {
    let mut options = AgentOptions::new(AgentId::new(session.to_owned()), "assistant");
    if let Some((provider, model)) = &request.model {
        options.presenter.model = Some(ModelRef::new(provider.clone(), model.clone()));
    }
    if let Some(agent) = &request.agent {
        options.agent_type = agent.clone();
    }
    if let Some(system_prompt) = &request.system_prompt {
        options.system_prompt = system_prompt.clone();
    }
    if request.allowed_tools.is_some() || !request.disallowed_tools.is_empty() {
        options.presenter.tool_policy = Some(ToolPolicy {
            allow: request.allowed_tools.clone(),
            deny: request.disallowed_tools.clone(),
            ..ToolPolicy::default()
        });
    }
    options
}

fn failure(reason: &str) -> HeadlessOutcome {
    HeadlessOutcome {
        reply: None,
        failure: Some(reason.to_owned()),
    }
}

fn agent_error(error: AgentError) -> io::Error {
    let kind = match error {
        AgentError::NotFound
        | AgentError::SessionNotFound
        | AgentError::UnknownId
        | AgentError::ReportExpired => io::ErrorKind::NotFound,
        AgentError::Closing
        | AgentError::ClosingDuringCreation
        | AgentError::Disposed
        | AgentError::RuntimeClosed
        | AgentError::SessionUnavailable => io::ErrorKind::NotConnected,
        AgentError::InstanceLimit | AgentError::QueueFull => io::ErrorKind::WouldBlock,
        AgentError::InvalidInput => io::ErrorKind::InvalidInput,
        AgentError::AgentOptionsConflict | AgentError::StaleInstance | AgentError::StaleReport => {
            io::ErrorKind::AlreadyExists
        }
        _ => io::ErrorKind::Other,
    };
    io::Error::new(kind, error)
}

#[cfg(test)]
#[path = "../tests/unit/runtime.rs"]
mod tests;
