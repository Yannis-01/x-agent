//! Owns only standalone startup, readiness and shutdown around a headless task.
use agent_runtime_contracts::execution_and_scheduling::RuntimeLifecycle;
use agent_runtime_contracts::services::AgentRuntimeService;
use codeagent_plugin_cli_headless_commands::{
    HeadlessOutcome, HeadlessRequest,
    runtime::{create_prompt_session, settle_prompt, submit_in_session},
};
use codeagent_plugin_permission_approval::contracts::services::permission_approval::PermissionApprovalService;
use context_management_contracts::session::service::SessionService;
use core_runtime_services::LaunchMode;
use std::{io, time::Duration};
use tokio::sync::oneshot;
/// What the service start hands to the headless run.
pub(super) struct Hook {
    pub(super) request: HeadlessRequest,
    pub(super) record: super::private_runs::Run,
    pub(super) done: oneshot::Sender<io::Result<HeadlessOutcome>>,
}

/// Waits for the permission listeners and agent runtime, creates a
/// session, runs the prompt in it and reports the outcome.
/// The outcome is reported first; the halt signal then lets the service shut down.
pub(super) async fn drive(
    sessions: cordis_rs::ServiceRef<SessionService>,
    context: cordis_rs::Context,
    hook: Hook,
    halt: oneshot::Sender<()>,
) {
    let outcome = async {
        // Create the session once. During startup the kernel facade can be
        // replaced while the final tool catalog is frozen, so retrying the
        // whole helper would create duplicate sessions and audit records.
        let request = hook.request;
        let session = create_prompt_session(&sessions, &request).await?;
        let (runtime, accepted) =
            submit_when_runtime_is_stable(&context, session, &request).await?;
        let record = hook.record.clone();
        let receipt = accepted.clone();
        // A failed audit write must never cause a second submission.
        let _ = tokio::task::spawn_blocking(move || record.accept(receipt)).await;
        let (result, run_id) = settle_prompt(&runtime, accepted).await?;
        if result.reply.is_some()
            && let Some(id) = run_id
        {
            hook.record.settled(id);
        }
        Ok(result)
    }
    .await;

    let _ = hook.done.send(outcome);
    let _ = halt.send(());
}

/// Submit against the current runtime generation, tolerating the short window
/// in which the startup catalog refreeze retires the previous generation.
async fn submit_when_runtime_is_stable(
    context: &cordis_rs::Context,
    session: core_contracts::SessionId,
    request: &HeadlessRequest,
) -> io::Result<(
    cordis_rs::ServiceRef<AgentRuntimeService>,
    codeagent_plugin_cli_headless_commands::HeadlessAccepted,
)> {
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    loop {
        if let Ok(runtime) = wait_for_runtime_once(context) {
            // The first facade can be replaced once the coordination tools are
            // registered and the final kernel catalog is frozen. Require the
            // same provider to remain open across a short quiet window before
            // submitting so the receipt belongs to the final generation.
            let provider = runtime.provider();
            tokio::time::sleep(Duration::from_millis(300)).await;
            let stable = wait_for_runtime_once(context)
                .ok()
                .filter(|current| current.provider() == provider);
            if let Some(runtime) = stable {
                match submit_in_session(
                    &runtime,
                    session.clone(),
                    request,
                    core_runtime_services::http_server::RequestPrincipal::Launcher,
                )
                .await
                {
                    Ok(accepted) => return Ok((runtime, accepted)),
                    Err(error) if error.kind() == io::ErrorKind::NotConnected => {}
                    Err(error) => return Err(error),
                }
            }
        }
        if std::time::Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "agent runtime did not become available in time",
            ));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn wait_for_runtime_once(
    context: &cordis_rs::Context,
) -> Result<cordis_rs::ServiceRef<AgentRuntimeService>, ()> {
    if context.get::<PermissionApprovalService>().is_err()
        || context
            .get::<permission_contracts::SessionPermissionModeSwitchService>()
            .is_err()
    {
        return Err(());
    }
    let service = context.get::<AgentRuntimeService>().map_err(|_| ())?;
    service
        .call(|service, _| service.api.lifecycle() == RuntimeLifecycle::Open)
        .ok()
        .filter(|open| *open)
        .map(|_| service)
        .ok_or(())
}

/// Only a private print process changes the host launch context.
pub(super) fn launch_mode(headless: bool) -> LaunchMode {
    if headless {
        LaunchMode::NonInteractiveCli
    } else {
        LaunchMode::Interactive
    }
}

#[cfg(test)]
#[path = "../../tests/unit/cli/tests/headless.rs"]
mod tests;
