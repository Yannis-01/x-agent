//! Owns only standalone startup, readiness and shutdown around a headless task.
use agent_runtime_contracts::execution_and_scheduling::RuntimeLifecycle;
use agent_runtime_contracts::services::AgentRuntimeService;
use codeagent_plugin_cli_headless_commands::{
    HeadlessOutcome, HeadlessRequest, runtime::run_prompt,
};
use context_management_contracts::session::service::SessionService;
use std::{io, net::SocketAddr, time::Duration};
use tokio::{net::TcpStream, sync::oneshot};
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
