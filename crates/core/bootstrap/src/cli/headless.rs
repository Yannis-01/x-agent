//! Submits one prompt to the assembled agent runtime and stops the service when it settles.
use agent_runtime_contracts::execution_and_scheduling::{
    AgentError, AgentId, AgentOptions, Prompt, RunAgentRequest, SubmissionOutcome,
};
use codeagent_plugin_agent_runtime::v2::runtime::AgentRuntime;
use codeagent_plugin_cli_headless_commands::HeadlessOutcome;
use core_contracts::SessionId;
use std::{io, net::SocketAddr, sync::Arc, time::Duration};
use tokio::{net::TcpStream, sync::oneshot};

/// What the service start hands to the headless run.
pub(super) struct Hook {
    pub(super) prompt: String,
    pub(super) done: oneshot::Sender<io::Result<HeadlessOutcome>>,
}

/// Waits until the service accepts connections, runs the prompt and reports the outcome.
/// The outcome is reported first; the halt signal then lets the service shut down.
pub(super) async fn drive(
    runtime: Arc<AgentRuntime>,
    address: SocketAddr,
    hook: Hook,
    halt: oneshot::Sender<()>,
) {
    let outcome = match wait_for_listener(address).await {
        Ok(()) => run_prompt(&runtime, hook.prompt).await,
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

async fn run_prompt(runtime: &AgentRuntime, prompt: String) -> io::Result<HeadlessOutcome> {
    // 每次运行使用新的会话，提示词之间互不影响。
    let session = format!("headless-{}", random_suffix()?);
    let request = RunAgentRequest::new(
        SessionId::from(session.clone()),
        Prompt::text(prompt),
        AgentOptions::new(AgentId::new(session.clone()), "assistant"),
    );
    let receipt = runtime
        .run_agent(request)
        .await
        .map_err(|error: AgentError| io::Error::other(error.to_string()))?;
    let report = runtime
        .get(&SessionId::from(session))
        .ok_or_else(|| io::Error::other("the agent runtime has no instance for the run"))?
        .wait(receipt.submission_id)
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

fn random_suffix() -> io::Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(io::Error::other)?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}
