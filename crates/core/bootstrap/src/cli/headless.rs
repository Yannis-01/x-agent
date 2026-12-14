//! Submits one prompt to the assembled agent runtime and stops the service when it settles.
use agent_runtime_contracts::execution_and_scheduling::{
    AgentError, AgentId, AgentOptions, ModelRef, Prompt, RunAgentRequest, RuntimeLifecycle,
    SubmissionOutcome, ToolPolicy,
};
use agent_runtime_contracts::services::AgentRuntimeService;
use codeagent_plugin_cli_headless_commands::{
    HeadlessOutcome, HeadlessRequest, PermissionMode as HeadlessPermissionMode,
};
use context_management_contracts::context::PermissionMode;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::{CreateSessionParams, SessionError};
use core_contracts::SessionId;
use core_runtime_services::LaunchMode;
use std::{collections::BTreeMap, io, net::SocketAddr, time::Duration};
use tokio::{net::TcpStream, sync::oneshot};

#[cfg(test)]
#[path = "../../tests/unit/cli/tests/headless.rs"]
mod tests;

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
            Ok(runtime) => run_prompt(&runtime, &sessions, &hook.request).await,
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
    request: &HeadlessRequest,
) -> io::Result<HeadlessOutcome> {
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
        .call_async(|service, _| async move {
            core_runtime_services::llm::with_model_route_principal(
                Some(core_runtime_services::http_server::RequestPrincipal::Launcher),
                service.api.run_agent(submission),
            )
            .await
        })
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

fn session_params(request: &HeadlessRequest) -> CreateSessionParams {
    CreateSessionParams {
        agent: request.agent.clone(),
        model: request
            .model
            .as_ref()
            .map(|(provider, model)| format!("{provider}/{model}")),
        permission_mode: request.permission_mode.map(permission_mode),
        // 创建会话的请求参数会随 session/created 转交给各插件；权限模块从中读取初始权限模式，
        // 以及只对该会话生效的额外工作目录。
        params: session_params_map(request),
        ..Default::default()
    }
}

fn session_params_map(request: &HeadlessRequest) -> BTreeMap<String, serde_json::Value> {
    let mut params = BTreeMap::new();
    if let Some(mode) = request.permission_mode {
        params.insert(
            "permission_mode".to_owned(),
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

/// 判定本次进程的启动方式：只有一次性的 `-p`/`--print` 运行没有可以实时答复的用户，
/// 属于非交互式 CLI 启动；其余启动方式（TUI、SDK、`serve`、托管服务）一律是交互式。
///
/// 结论由宿主发布为进程级启动上下文，运行请求不再逐次携带。
pub(super) fn launch_mode(headless: bool) -> LaunchMode {
    if headless {
        LaunchMode::NonInteractiveCli
    } else {
        LaunchMode::Interactive
    }
}

/// 组装一次提交：模型、系统提示词和工具名单原样交给运行时，缺省项由运行时补全。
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
