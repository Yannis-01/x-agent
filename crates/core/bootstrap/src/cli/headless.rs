//! Owns only standalone startup, readiness and shutdown around a headless task.
use agent_runtime_contracts::execution_and_scheduling::RuntimeLifecycle;
use agent_runtime_contracts::services::AgentRuntimeService;
use codeagent_plugin_cli_headless_commands::{
    HeadlessOutcome, HeadlessRequest,
    runtime::{settle_prompt, submit_prompt},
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
    let outcome = match wait_for_runtime(&context).await {
        Ok(runtime) => {
            async {
                let accepted = submit_prompt(
                    &runtime,
                    &sessions,
                    &hook.request,
                    core_runtime_services::http_server::RequestPrincipal::Launcher,
                )
                .await?;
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
            .await
        }
        Err(error) => Err(error),
    };
    let _ = hook.done.send(outcome);
    let _ = halt.send(());
}

// A bound socket and an open scheduler can both precede mount_permissions.
// SessionCreated must reach the permission evaluator before the first model turn.
async fn wait_for_runtime(
    context: &cordis_rs::Context,
) -> io::Result<cordis_rs::ServiceRef<AgentRuntimeService>> {
    let deadline = Duration::from_secs(60);
    let started = std::time::Instant::now();
    loop {
        if context.get::<PermissionApprovalService>().is_ok()
            && context
                .get::<permission_contracts::SessionPermissionModeSwitchService>()
                .is_ok()
            && let Ok(service) = context.get::<AgentRuntimeService>()
        {
            let open = service
                .call(|service, _| service.api.lifecycle() == RuntimeLifecycle::Open)
                .unwrap_or(false);
            if open {
                return Ok(service);
            }
        }
        if started.elapsed() >= deadline {
            return Err(io::Error::other(
                "agent or permission services did not become ready in time",
            ));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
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
