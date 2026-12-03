//! Foreground shell semantics over the shared subprocess port.
//!
//! The host selects interpreter programs explicitly. This module prepares
//! interpreter arguments, merges bounded UTF-8 output, and translates caller
//! cancellation/deadlines into the subprocess token. It never creates an OS
//! process directly. Subprocess ownership and exit confirmation remain with the
//! subprocess provider's host, including after a caller drops its wait.

use core_contracts::CancellationToken;
use std::{
    ffi::OsString,
    future::pending,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use subprocess_contracts::{
    SubprocessError, SubprocessExecutor, SubprocessExecutorService, SubprocessHandle,
    SubprocessOutputMode, SubprocessSpec, SubprocessStdin,
};
use tool_execution_contracts::{
    ShellError, ShellExecutor, ShellFuture, ShellKind, ShellOutcome, ShellRequest,
};

/// Trusted interpreter selection. `None` makes that requested kind unavailable;
/// a Bash request is never silently executed by a different interpreter.
#[derive(Clone, Debug)]
pub struct ShellExecutorConfig {
    /// Absolute path or executable name resolved using the request environment.
    pub bash: Option<OsString>,
    /// Explicit PowerShell 5.1/pwsh selection, resolved through the same port.
    pub powershell: Option<OsString>,
    /// Native termination grace; a shell timeout does not skip resource cleanup.
    pub termination_grace: Duration,
}

impl ShellExecutorConfig {
    pub(crate) fn validate(&self) -> Result<(), ShellError> {
        if self.termination_grace.is_zero()
            || Instant::now().checked_add(self.termination_grace).is_none()
            || [&self.bash, &self.powershell]
                .into_iter()
                .flatten()
                .any(|program| program.is_empty())
        {
            return Err(ShellError::InvalidRequest {
                detail: "interpreter names must be nonempty and termination grace positive and representable".into(),
            });
        }
        Ok(())
    }
}

// One bounded Cordis call record. The native provider retains actual resources;
// this handle only permits re-observation after the caller drops its future.
pub(crate) struct ShellRunControl {
    pub(crate) cancellation: CancellationToken,
    pub(crate) process: Mutex<Option<Arc<dyn SubprocessHandle>>>,
}

impl ShellRunControl {
    pub(crate) fn new() -> Self {
        Self {
            cancellation: CancellationToken::new(),
            process: Mutex::new(None),
        }
    }
}

/// A real foreground [`ShellExecutor`] suitable for [`tool_execution_contracts::ShellExecutorService`].
///
/// This provider does not own a Cordis generation or publish a service itself.
/// The application retains the subprocess host independently. Cancellation or a
/// timeout requests termination and waits for the actual subprocess result;
/// operation errors remain errors rather than fabricated successful cleanup.
/// Poll requests on a Tokio runtime with its time driver enabled.
#[derive(Clone)]
pub struct LocalShellExecutor {
    subprocess: SubprocessExecutorService,
    config: ShellExecutorConfig,
}

impl LocalShellExecutor {
    /// Binds the shared subprocess service and validates explicit host settings.
    pub fn new(
        subprocess: SubprocessExecutorService,
        config: ShellExecutorConfig,
    ) -> Result<Self, ShellError> {
        config.validate()?;
        Ok(Self { subprocess, config })
    }

    pub(crate) async fn run_scoped(
        &self,
        request: ShellRequest,
        control: &ShellRunControl,
    ) -> Result<ShellOutcome, ShellError> {
        self.run(request, Some(control)).await
    }

    async fn run(
        &self,
        request: ShellRequest,
        control: Option<&ShellRunControl>,
    ) -> Result<ShellOutcome, ShellError> {
        request.validate()?;
        if is_cancelled(&request.cancellation, control) {
            return Err(ShellError::Cancelled);
        }
        let deadline = request
            .timeout
            .map(|timeout| {
                Instant::now()
                    .checked_add(timeout)
                    .ok_or_else(|| ShellError::InvalidRequest {
                        detail: "shell timeout is not representable".into(),
                    })
            })
            .transpose()?;
        let program = match request.kind {
            ShellKind::Bash => self.config.bash.as_ref(),
            ShellKind::PowerShell => self.config.powershell.as_ref(),
        }
        .ok_or(ShellError::Unavailable)?;
        let program = {
            let resolving = self.subprocess.resolve_executable(program, &request.env);
            tokio::pin!(resolving);
            tokio::select! {
                biased;
                _ = cancelled(&request.cancellation, control) => return Err(ShellError::Cancelled),
                _ = expired(deadline) => return Ok(empty_timeout()),
                result = &mut resolving => result.map_err(map_error)?,
            }
        };
        // Async resolution cannot detach the original caller's cancellation.
        if is_cancelled(&request.cancellation, control) {
            return Err(ShellError::Cancelled);
        }
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            return Ok(empty_timeout());
        }
        let stop = control.map_or_else(CancellationToken::new, |control| {
            control.cancellation.clone()
        });
        let _stop_on_drop = StopOnDrop(stop.clone());
        let process = self
            .subprocess
            .spawn(SubprocessSpec {
                program,
                args: arguments(request.kind, &request.script),
                cwd: request.cwd,
                env: request.env,
                stdin: SubprocessStdin::Ignore,
                stdout: SubprocessOutputMode::Capture {
                    max_bytes: request.output_limit_bytes,
                },
                stderr: SubprocessOutputMode::Capture {
                    max_bytes: request.output_limit_bytes,
                },
                merge_output: true,
                termination_grace: self.config.termination_grace,
                cancellation: stop.clone(),
            })
            .map_err(execution_error)?;
        if let Some(control) = control {
            *control
                .process
                .lock()
                .expect("shell process receipt poisoned") = Some(process.clone());
        }
        let waiting = process.wait();
        tokio::pin!(waiting);
        let (result, timed_out, was_cancelled) = tokio::select! {
            // A completed execution keeps its real result when cancellation
            // becomes observable in the same poll.
            biased;
            result = &mut waiting => (result, false, false),
            _ = cancelled(&request.cancellation, control) => {
                stop.cancel();
                (waiting.await, false, true)
            },
            _ = expired(deadline) => {
                stop.cancel();
                (waiting.await, true, false)
            },
        };
        let result = result.map_err(execution_error)?;
        let (stdout, stdout_cut) = decode_tail(&result.stdout.bytes, request.output_limit_bytes);
        let (stderr, stderr_cut) = decode_tail(&result.stderr.bytes, request.output_limit_bytes);
        Ok(ShellOutcome {
            exit_code: result.exit_code,
            signal: result.signal,
            stdout,
            stderr,
            truncated: result.stdout.truncated
                || result.stderr.truncated
                || stdout_cut
                || stderr_cut,
            timed_out,
            cancelled: was_cancelled,
        })
    }
}

impl ShellExecutor for LocalShellExecutor {
    fn execute(&self, request: ShellRequest) -> ShellFuture<'_> {
        Box::pin(self.run(request, None))
    }
}

struct StopOnDrop(CancellationToken);
impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

fn arguments(kind: ShellKind, script: &str) -> Vec<OsString> {
    match kind {
        ShellKind::Bash => [
            "--noprofile",
            "--norc",
            "-c",
            "--",
            script,
            "codeagent-shell",
        ]
        .into_iter()
        .map(OsString::from)
        .collect(),
        ShellKind::PowerShell => {
            // Both Windows PowerShell 5.1 and pwsh support this UTF-8 setup.
            // The caller's script remains one argument, with no shell quoting
            // or interpolation performed by a parent command interpreter.
            let script = format!(
                "[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)\n$OutputEncoding = [Console]::OutputEncoding\n{script}"
            );
            ["-NoLogo", "-NoProfile", "-NonInteractive", "-Command"]
                .into_iter()
                .map(OsString::from)
                .chain([OsString::from(script)])
                .collect()
        }
    }
}

fn is_cancelled(token: &CancellationToken, control: Option<&ShellRunControl>) -> bool {
    token.is_cancelled() || control.is_some_and(|control| control.cancellation.is_cancelled())
}

async fn cancelled(token: &CancellationToken, control: Option<&ShellRunControl>) {
    // The shared L0 token is an atomic flag, not a notification primitive.
    while !is_cancelled(token, control) {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn expired(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)).await,
        None => pending::<()>().await,
    }
}

fn empty_timeout() -> ShellOutcome {
    ShellOutcome {
        exit_code: None,
        signal: None,
        stdout: String::new(),
        stderr: String::new(),
        truncated: false,
        timed_out: true,
        cancelled: false,
    }
}

fn map_error(error: SubprocessError) -> ShellError {
    match error {
        SubprocessError::ExecutableNotFound { .. } | SubprocessError::Unavailable => {
            ShellError::Unavailable
        }
        SubprocessError::Cancelled => ShellError::Cancelled,
        error => ShellError::Execution {
            detail: error.to_string(),
        },
    }
}

fn execution_error(error: SubprocessError) -> ShellError {
    // Once spawn was attempted, a provider failure is not proof that no
    // execution or side effect happened. Preserve it as an execution failure.
    ShellError::Execution {
        detail: error.to_string(),
    }
}

fn decode_tail(bytes: &[u8], limit: usize) -> (String, bool) {
    let text = String::from_utf8_lossy(bytes);
    if text.len() <= limit {
        return (text.into_owned(), false);
    }
    // Keep the tail at or below the byte limit without splitting a character.
    // When the limit is narrower than the last character, the tail is empty.
    let minimum = text.len() - limit;
    let start = text
        .char_indices()
        .map(|(index, _)| index)
        .find(|&index| index >= minimum)
        .unwrap_or(text.len());
    (text[start..].to_owned(), true)
}
