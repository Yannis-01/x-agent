//! Submits one prompt to the assembled agent runtime and stops the service when it settles.
use agent_runtime_contracts::execution_and_scheduling::{
    AgentError, AgentId, AgentOptions, ModelRef, Prompt, RunAgentRequest, RuntimeLifecycle,
    SubmissionOutcome, ToolPolicy,
};
use agent_runtime_contracts::services::AgentRuntimeService;
use codeagent_plugin_cli_headless_commands::{HeadlessOutcome, HeadlessRequest};
use codeagent_plugin_permission::contracts::permission::{
    EvaluationScope, ManageSessionPermissionMode, ModeSelection,
};
use codeagent_plugin_permission::contracts::services::permission::SessionPermissionModeService;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::{CreateSessionParams, SessionError};
use std::{io, net::SocketAddr, time::Duration};
use tokio::{net::TcpStream, sync::oneshot};

/// 无头模式没有审批交互通道，会话默认跳过审批；规则里的显式拒绝仍然生效。
const HEADLESS_PERMISSION_MODE: &str = "bypassPermissions";

/// What the service start hands to the headless run.
pub(super) struct Hook {
    pub(super) request: HeadlessRequest,
    pub(super) done: oneshot::Sender<io::Result<HeadlessOutcome>>,
}

/// Waits until the service accepts connections and the agent runtime is published, creates a
/// session, runs the prompt in it and reports the outcome.
/// The outcome is reported first; the halt signal then lets the service shut down.
pub(super) async fn drive(
    sessions: cordis_rs::ServiceRef<SessionService>,
    context: cordis_rs::Context,
    address: SocketAddr,
    hook: Hook,
    halt: oneshot::Sender<()>,
) {
    let outcome = match wait_for_listener(address).await {
        Ok(()) => match wait_for_runtime(&context).await {
            Ok(runtime) => run_prompt(&runtime, &sessions, &context, &hook.request).await,
            Err(error) => Err(error),
        },
        Err(error) => Err(error),
    };
    let _ = hook.done.send(outcome);
    let _ = halt.send(());
}

async fn wait_for_listener(address: SocketAddr) -> io::Result<()> {
    let deadline = Duration::from_secs(60);
    let started = std::time::Instant::now();
    while started.elapsed() < deadline {
        if TcpStream::connect(address).await.is_ok() {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Err(io::Error::other(
        "the agent runtime did not become ready in time",
    ))
}

/// 运行时在模型服务发布之后才挂载，所以按代次轮询，直到它出现并接受输入。
async fn wait_for_runtime(
    context: &cordis_rs::Context,
) -> io::Result<cordis_rs::ServiceRef<AgentRuntimeService>> {
    let deadline = Duration::from_secs(60);
    let started = std::time::Instant::now();
    loop {
        if let Ok(service) = context.get::<AgentRuntimeService>() {
            let open = service
                .call(|service, _| service.api.lifecycle() == RuntimeLifecycle::Open)
                .unwrap_or(false);
            if open {
                return Ok(service);
            }
        }
        if started.elapsed() >= deadline {
            return Err(io::Error::other(
                "the agent runtime did not become ready in time",
            ));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn run_prompt(
    runtime: &cordis_rs::ServiceRef<AgentRuntimeService>,
    sessions: &cordis_rs::ServiceRef<SessionService>,
    context: &cordis_rs::Context,
    request: &HeadlessRequest,
) -> io::Result<HeadlessOutcome> {
    // 每次运行先经会话服务创建新会话，提示词之间互不影响；会话 ID 的生成规则归会话服务。
    let created = sessions
        .call_async(|service, _| async move {
            service
                .api
                .create_session(CreateSessionParams::default())
                .await
        })
        .await
        .map_err(|_| io::Error::other("the session service is not available"))?
        .map_err(|error: SessionError| {
            io::Error::other(format!("the session could not be created: {error:?}"))
        })?;
    let session = created.context.session_id;
    // 无头模式没有审批交互通道：会话建立后切到 bypassPermissions，显式 Deny 仍然生效。
    if let Ok(modes) = context.get::<SessionPermissionModeService>() {
        let scope = EvaluationScope {
            subject: "headless".into(),
            workspace: None,
            session: session.to_string(),
        };
        modes
            .call_async(|service, _| async move {
                service
                    .set_session_permission_mode(ModeSelection::new(
                        scope,
                        HEADLESS_PERMISSION_MODE,
                    ))
                    .await
            })
            .await
            .map_err(|error| io::Error::other(error.to_string()))?
            .map_err(|error| {
                io::Error::other(format!("headless permission mode failed: {error:?}"))
            })?;
    }
    // 选项只做转交：模型、系统提示词和工具名单原样交给运行时，缺省项由运行时补全。
    let mut options = AgentOptions::new(AgentId::new(session.as_str().to_owned()), "assistant");
    if let Some((provider, model)) = &request.model {
        options.model = Some(ModelRef::new(provider.clone(), model.clone()));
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
    let submission = RunAgentRequest::new(
        session.clone(),
        Prompt::text(request.prompt.clone()),
        options,
    );
    let receipt = runtime
        .call_async(|service, _| async move { service.api.run_agent(submission).await })
        .await
        .map_err(|_| io::Error::other("the agent runtime is not available"))?
        .map_err(|error: AgentError| io::Error::other(error.to_string()))?;
    let report = runtime
        .call_async(|service, _| async move {
            service
                .api
                .wait_submission(&session, &receipt.submission_id)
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

fn failure(reason: &str) -> HeadlessOutcome {
    HeadlessOutcome {
        reply: None,
        failure: Some(reason.to_owned()),
    }
}
