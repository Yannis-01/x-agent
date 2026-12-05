//! Submits one prompt to the assembled agent runtime and stops the service when it settles.
use agent_runtime_contracts::execution_and_scheduling::{
    AgentError, AgentId, AgentOptions, ModelRef, Prompt, RunAgentRequest, SubmissionOutcome,
    ToolPolicy,
};
use codeagent_plugin_cli_headless_commands::{HeadlessOutcome, HeadlessRequest, RuntimeCapture};
use core_contracts::SessionId;
use std::{io, net::SocketAddr, time::Duration};
use tokio::{net::TcpStream, sync::oneshot};

/// What the service start hands to the headless run.
pub(super) struct Hook {
    pub(super) request: HeadlessRequest,
    pub(super) done: oneshot::Sender<io::Result<HeadlessOutcome>>,
}

/// Waits until the service accepts connections, runs the prompt and reports the outcome.
/// The outcome is reported first; the halt signal then lets the service shut down.
pub(super) async fn drive(
    capture: RuntimeCapture,
    address: SocketAddr,
    hook: Hook,
    halt: oneshot::Sender<()>,
) {
    let outcome = match wait_for_listener(address).await {
        Ok(()) => run_prompt(&capture, &hook.request).await,
        Err(error) => Err(error),
    };
    let _ = hook.done.send(outcome);
    let _ = halt.send(());
}

async fn wait_for_listener(address: SocketAddr) -> io::Result<()> {
    let deadline = Duration::from_secs(60);
    let started = std::time::Instant::now();
    while started.elapsed() < deadline {
        // 服务在开始监听之前已完成运行时装配，连接成功即表示可以提交对话。
        if TcpStream::connect(address).await.is_ok() {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Err(io::Error::other(
        "the agent runtime did not become ready in time",
    ))
}

async fn run_prompt(
    capture: &RuntimeCapture,
    request: &HeadlessRequest,
) -> io::Result<HeadlessOutcome> {
    // 每次运行使用新的会话，提示词之间互不影响。
    let session = new_session_id()?;
    // 选项只做转交：模型、系统提示词和工具名单原样交给运行时，缺省项由运行时补全。
    let mut options = AgentOptions::new(AgentId::new(session.clone()), "assistant");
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
    let session_id = SessionId::from(session);
    let submission = RunAgentRequest::new(
        session_id.clone(),
        Prompt::text(request.prompt.clone()),
        options,
    );
    // 服务刚监听时运行时会随模型服务重启一次；遇上一代正在关闭就等下一代开放后重试。
    let deadline = Duration::from_secs(30);
    let started = std::time::Instant::now();
    let receipt = loop {
        let result = match capture.open() {
            Some(runtime) => runtime.api.run_agent(submission.clone()).await,
            None => Err(AgentError::RuntimeClosed),
        };
        match result {
            Ok(receipt) => break receipt,
            Err(AgentError::RuntimeClosed) if started.elapsed() < deadline => {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(error) => {
                return Err(io::Error::other(error.to_string()));
            }
        }
    };
    let runtime = capture
        .open()
        .ok_or_else(|| io::Error::other("the agent runtime closed before the run finished"))?;
    let report = runtime
        .api
        .wait_submission(&session_id, &receipt.submission_id)
        .await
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

/// 会话 ID 必须是 UUID 形状，会话管理模块按此校验后才登记会话记录后端。
fn new_session_id() -> io::Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(io::Error::other)?;
    let hex: Vec<String> = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    let group = |range: std::ops::Range<usize>| hex[range].concat();
    Ok(format!(
        "{}-{}-{}-{}-{}",
        group(0..4),
        group(4..6),
        group(6..8),
        group(8..10),
        group(10..16)
    ))
}
