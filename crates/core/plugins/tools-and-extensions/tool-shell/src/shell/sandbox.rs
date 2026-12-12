//! Sandbox takeover of shell process starts.
//!
//! Every start is offered to [`ShellSpawnEvent`] listeners before the local
//! host creates a process. A listener either delegates to the local start or
//! returns a process or a failure of its own. Whether a failure may fall back
//! to the local host is the sandbox's decision, carried in its answer; the
//! Shell layer keeps no sandbox configuration.

use cordis_plugin_sdk::{CallbackError, Context, EventRouting};
use shell_contracts::{
    SandboxProcess, ShellError, ShellExecution, ShellFuture, ShellOutcome, ShellSandboxReturn,
    ShellSpawnEvent, ShellSpawnRequest, ShellTerminateFuture,
};
use std::sync::{Arc, Mutex};
use subprocess_contracts::{
    CapturedStream, SubprocessError, SubprocessFuture, SubprocessHandle, SubprocessOutcome,
};

/// The process of one start, with the route that produced it.
pub(crate) struct Started {
    pub(crate) handle: Arc<dyn SubprocessHandle>,
    /// `Confined` for a process a sandbox started, `Fallback` after a failed
    /// takeover that allowed the local host to run, and `None` when no sandbox
    /// took the call.
    pub(crate) execution: Option<ShellExecution>,
}

/// Run one start through the sandbox waterfall.
///
/// `local` starts the process on this host with the launch the sandbox saw. It
/// is the terminal of the waterfall, so it runs when every listener delegates,
/// and again when a listener fails and allows a fallback.
pub(crate) async fn start(
    events: &Context,
    request: ShellSpawnRequest,
    local: impl Fn(ShellSpawnRequest) -> Result<Arc<dyn SubprocessHandle>, ShellError>
    + Send
    + Sync
    + 'static,
) -> Result<Started, ShellError> {
    // The terminal records the process it started, which happens only when a
    // listener delegated the call instead of taking it.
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
                    .map(|handle| ShellSandboxReturn::Handle(Arc::new(LocalAsSandbox(handle))))
                    .map_err(CallbackError::with_source)
            }
        });
    let answer = match dispatch.await {
        Ok(answer) => answer,
        Err(_) => ShellSandboxReturn::Failure {
            fallback: true,
            detail: "sandbox listener failed without an answer".into(),
        },
    };
    let origin = &offered.origin;
    let session = origin.session_id.as_deref();
    let call = origin.tool_call_id.as_deref();
    let job = origin.job_id.as_deref();
    // A listener may delegate to the local start and then fail. The process
    // it started is already running, so no answer may start a second one.
    if let Some(handle) = terminal.lock().expect("sandbox terminal poisoned").take() {
        if matches!(answer, ShellSandboxReturn::Failure { .. }) {
            tracing::warn!(
                target: "codeagent_shell_sandbox",
                session_id = session,
                tool_call_id = call,
                job_id = job,
                "shell_sandbox_failed_after_local_start"
            );
        }
        return Ok(Started {
            handle,
            execution: None,
        });
    }
    match answer {
        ShellSandboxReturn::Handle(process) => {
            tracing::info!(
                target: "codeagent_shell_sandbox",
                session_id = session,
                tool_call_id = call,
                job_id = job,
                "shell_sandbox_confined"
            );
            Ok(Started {
                handle: Arc::new(SandboxAsLocal { process }),
                execution: Some(ShellExecution::Confined),
            })
        }
        ShellSandboxReturn::Failure {
            fallback: true,
            detail: _,
        } => {
            tracing::warn!(
                target: "codeagent_shell_sandbox",
                session_id = session,
                tool_call_id = call,
                job_id = job,
                "shell_sandbox_fallback"
            );
            started(offered).map(|handle| Started {
                handle,
                execution: Some(ShellExecution::Fallback),
            })
        }
        ShellSandboxReturn::Failure {
            fallback: false,
            detail,
        } => {
            tracing::warn!(
                target: "codeagent_shell_sandbox",
                session_id = session,
                tool_call_id = call,
                job_id = job,
                "shell_sandbox_rejected"
            );
            Err(ShellError::SandboxRejected { detail })
        }
    }
}

/// A locally started process behind the sandbox process port. It is what the
/// waterfall's terminal returns, so that every listener sees one type.
struct LocalAsSandbox(Arc<dyn SubprocessHandle>);

impl SandboxProcess for LocalAsSandbox {
    fn wait(&self) -> ShellFuture<'_> {
        let waiting = self.0.wait();
        Box::pin(async move {
            let outcome = waiting.await.map_err(execution_error)?;
            Ok(ShellOutcome {
                exit_code: outcome.exit_code,
                signal: outcome.signal,
                stdout: String::from_utf8_lossy(&outcome.stdout.bytes).into_owned(),
                stderr: String::from_utf8_lossy(&outcome.stderr.bytes).into_owned(),
                truncated: outcome.stdout.truncated || outcome.stderr.truncated,
                timed_out: false,
                cancelled: false,
                execution: ShellExecution::Local,
            })
        })
    }

    fn terminate(&self) -> ShellTerminateFuture<'_> {
        let terminating = self.0.terminate();
        Box::pin(async move { terminating.await.map_err(execution_error) })
    }
}

fn execution_error(error: SubprocessError) -> ShellError {
    ShellError::Execution {
        detail: error.to_string(),
    }
}

/// A sandbox's process behind the local handle port, so waiting, termination
/// and job registration do not depend on where the process runs.
struct SandboxAsLocal {
    process: Arc<dyn SandboxProcess>,
}

impl SubprocessHandle for SandboxAsLocal {
    fn wait(&self) -> SubprocessFuture<'_, SubprocessOutcome> {
        let waiting = self.process.wait();
        Box::pin(async move {
            let outcome = waiting.await.map_err(shell_error)?;
            if outcome.cancelled {
                return Err(SubprocessError::Cancelled);
            }
            Ok(SubprocessOutcome {
                exit_code: outcome.exit_code,
                signal: outcome.signal,
                stdout: captured(outcome.stdout, outcome.truncated),
                stderr: captured(outcome.stderr, outcome.truncated),
            })
        })
    }

    fn terminate(&self) -> SubprocessFuture<'_, ()> {
        let terminating = self.process.terminate();
        Box::pin(async move { terminating.await.map_err(shell_error) })
    }
}

/// `SubprocessOutcome` has no timeout flag: a sandbox that timed the call out
/// reports it as a failure instead, so that the Shell layer can apply its own
/// foreground deadline exactly as it does for a local process.
fn captured(text: String, truncated: bool) -> CapturedStream {
    let bytes = text.into_bytes();
    let total_bytes = bytes.len() as u64;
    CapturedStream {
        bytes,
        truncated,
        total_bytes,
    }
}

fn shell_error(error: ShellError) -> SubprocessError {
    match error {
        ShellError::Cancelled => SubprocessError::Cancelled,
        error => SubprocessError::Wait {
            detail: error.to_string(),
        },
    }
}
