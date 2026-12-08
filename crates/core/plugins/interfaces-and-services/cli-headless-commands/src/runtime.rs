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
use std::io;
/// Submit and await a headless task without owning the host lifetime.
pub async fn run_prompt(
    runtime: &cordis_rs::ServiceRef<AgentRuntimeService>,
    sessions: &cordis_rs::ServiceRef<SessionService>,
    request: &HeadlessRequest,
) -> io::Result<HeadlessOutcome> {
    let accepted = submit_prompt(runtime, sessions, request).await?;
    wait_prompt(runtime, accepted).await
}

/// Return the authoritative acceptance receipt before waiting for execution.
pub async fn submit_prompt(
    runtime: &cordis_rs::ServiceRef<AgentRuntimeService>,
    sessions: &cordis_rs::ServiceRef<SessionService>,
    request: &HeadlessRequest,
) -> io::Result<HeadlessAccepted> {
    // 每次运行先经会话服务创建新会话，提示词之间互不影响；会话 ID 的生成规则归会话服务。
    let session_params = session_params(request);
    let created = sessions
        .call_async(|service, _| async move { service.api.create_session(session_params).await })
        .await
        .map_err(|_| io::Error::other("the session service is not available"))?
        .map_err(|error: SessionError| {
            io::Error::other(format!("the session could not be created: {error:?}"))
        })?;
    let session = created.context.session_id;
    let submission = submission(request, session.clone());
    let receipt = runtime
        .call_async(|service, _| async move { service.api.run_agent(submission).await })
        .await
        .map_err(|_| io::Error::other("the agent runtime is not available"))?
        .map_err(|error: AgentError| io::Error::other(error.to_string()))?;
    Ok(HeadlessAccepted {
        session_id: session.to_string(),
        submission_id: receipt.submission_id.to_string(),
    })
}

/// Await an accepted task; dropping this wait does not cancel the submission.
pub async fn wait_prompt(
    runtime: &cordis_rs::ServiceRef<AgentRuntimeService>,
    accepted: HeadlessAccepted,
) -> io::Result<HeadlessOutcome> {
    let session = SessionId::from(accepted.session_id);
    let report = runtime
        .call_async(|service, _| async move {
            service
                .api
                .wait_submission(&session, &accepted.submission_id.into())
                .await
        })
        .await
        .map_err(|_| io::Error::other("the agent runtime is not available"))?
        .map_err(|error: AgentError| io::Error::other(error.to_string()))?;
    Ok(match report.outcome {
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
    })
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
        // 创建会话的请求参数会随 session/created 转交给各插件；权限模块从中读取初始权限模式。
        params: request
            .permission_mode
            .map(|mode| {
                [(
                    "permissionMode".to_owned(),
                    serde_json::to_value(permission_mode(mode))
                        .expect("permission mode is a plain string"),
                )]
                .into_iter()
                .collect()
            })
            .unwrap_or_default(),
        ..Default::default()
    }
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

/// 组装一次提交：模型、系统提示词和工具名单原样交给运行时，缺省项由运行时补全。
///
/// 一次性的 CLI 运行没有可实时答复的用户，因此按非交互式声明。
fn submission(request: &HeadlessRequest, session: SessionId) -> RunAgentRequest {
    let options = agent_options(request, session.as_str());
    let mut submission =
        RunAgentRequest::new(session, Prompt::text(request.prompt.clone()), options);
    submission.interactive = Some(false);
    submission
}

fn agent_options(request: &HeadlessRequest, session: &str) -> AgentOptions {
    let mut options = AgentOptions::new(AgentId::new(session.to_owned()), "assistant");
    if let Some((provider, model)) = &request.model {
        options.model = Some(ModelRef::new(provider.clone(), model.clone()));
    }
    if let Some(agent) = &request.agent {
        options.agent_type = agent.clone();
    }
    if let Some(system_prompt) = &request.system_prompt {
        options.system_prompt = system_prompt.clone();
    }
    if request.allowed_tools.is_some() || !request.disallowed_tools.is_empty() {
        options.tool_policy = Some(ToolPolicy {
            allow: request.allowed_tools.clone(),
            deny: request.disallowed_tools.clone(),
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

#[cfg(test)]
#[path = "../tests/unit/runtime.rs"]
mod tests;
