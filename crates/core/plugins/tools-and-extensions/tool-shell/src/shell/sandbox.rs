//! Sandbox takeover of shell process starts.
//!
//! Every start is offered to [`ShellSpawnEvent`] listeners before the local
//! host creates a process. A listener either settles the call with its final
//! result or passes it on. The waterfall's terminal starts the process on
//! this host and answers [`ShellSandboxReturn::Local`]. Whether a call runs
//! locally, in a sandbox, or not at all is decided entirely by the listeners;
//! the Shell layer keeps no sandbox configuration.

use cordis_plugin_sdk::{CallbackError, Context, EventRouting};
use shell_contracts::{ShellError, ShellSandboxReturn, ShellSpawnEvent, ShellSpawnRequest};
use std::sync::{Arc, Mutex};
use subprocess_contracts::SubprocessHandle;

/// How one start was settled.
pub(crate) enum Started {
    /// A process on this host that still has to be waited for.
    Local(Arc<dyn SubprocessHandle>),
    /// The call is settled; a listener produced this final result.
    Finished(shell_contracts::ShellOutcome),
}

/// Run one start through the sandbox waterfall.
///
/// `local` starts the process on this host with the launch the sandbox saw. It
/// is the terminal of the waterfall, so it runs when every listener passes the
/// call on.
pub(crate) async fn start(
    events: &Context,
    request: ShellSpawnRequest,
    local: impl Fn(ShellSpawnRequest) -> Result<Arc<dyn SubprocessHandle>, ShellError>
    + Send
    + Sync
    + 'static,
) -> Result<Started, ShellError> {
    // The terminal records the process it started. A listener may pass the
    // call on to the terminal and then answer with a result of its own; that
    // process is already running, so the Shell layer must keep it.
    let terminal = Arc::new(Mutex::new(None));
    let local = Arc::new(local);
    let started = {
        let terminal = terminal.clone();
        let local = local.clone();
        move |request: ShellSpawnRequest| -> Result<Arc<dyn SubprocessHandle>, ShellError> {
            let handle = local(request)?;
            *terminal.lock().expect("sandbox terminal poisoned") = Some(handle.clone());
            Ok(handle)
        }
    };
    let offered = request.clone();
    let for_terminal = started.clone();
    let dispatch = events
        .with_event_routing(EventRouting::Broadcast)
        .waterfall::<ShellSpawnEvent, _, _>(request, move |request| {
            let started = for_terminal.clone();
            async move {
                started(request)
                    .map(|_| ShellSandboxReturn::Local)
                    .map_err(CallbackError::with_source)
            }
        });
    let answer = match dispatch.await {
        Ok(answer) => answer,
        // A listener failed without an answer. Nothing else may happen to the
        // call: a sandbox that could not decide cannot be trusted to have left
        // the command alone.
        Err(_) => {
            if let Some(handle) = terminal.lock().expect("sandbox terminal poisoned").take() {
                return Ok(Started::Local(handle));
            }
            return Err(ShellError::Execution {
                detail: "a sandbox listener failed without answering".into(),
            });
        }
    };
    let origin = &offered.origin;
    let session = origin.session_id.as_deref();
    let call = origin.tool_call_id.as_deref();
    let valid = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.');
    let safe = |id: &&str| (1..=128).contains(&id.len()) && id.bytes().all(valid);
    // The terminal already started the process, so the listener that passed
    // the call on there did not settle it.
    if let Some(handle) = terminal.lock().expect("sandbox terminal poisoned").take() {
        if !matches!(answer, ShellSandboxReturn::Local) {
            agent_telemetry::event!(
                Warn,
                "shell_sandbox_answered_after_local_start",
                optional_session_id = session,
                optional_call_id = call,
            );
            tracing::warn!(
                target: "codeagent_shell_sandbox",
                session_id = session, tool_call_id = call.filter(safe),
                job_id = origin.job_id.as_deref().filter(safe),
                "shell_sandbox_answered_after_local_start"
            );
        }
        return Ok(Started::Local(handle));
    }
    match answer {
        ShellSandboxReturn::Local => started(offered).map(Started::Local),
        ShellSandboxReturn::Finished(outcome) => {
            agent_telemetry::event!(
                Info,
                "shell_sandbox_settled",
                optional_session_id = session,
                optional_call_id = call,
            );
            tracing::info!(
                target: "codeagent_shell_sandbox",
                session_id = session, tool_call_id = call.filter(safe),
                job_id = origin.job_id.as_deref().filter(safe),
                "shell_sandbox_settled"
            );
            Ok(Started::Finished(outcome))
        }
    }
}
