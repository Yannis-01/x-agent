//! Foreground shell semantics over the shared subprocess port.
//!
//! The host selects interpreter programs explicitly. This module prepares
//! interpreter arguments, merges bounded UTF-8 output, and translates caller
//! cancellation/deadlines into the subprocess token. It never creates an OS
//! process directly. Subprocess ownership and exit confirmation remain with the
//! subprocess provider's host, including after a caller drops its wait.

use cordis_plugin_sdk::Context;
use core_contracts::CancellationToken;
use shell_contracts::{
    ShellError, ShellExecution, ShellExecutor, ShellFuture, ShellKind, ShellOutcome, ShellProcess,
    ShellRequest, ShellSpawnOutput, ShellSpawnRequest, ShellStartFuture, ShellTerminateFuture,
};
use std::{
    ffi::OsString,
    future::pending,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use subprocess_contracts::{
    SubprocessError, SubprocessExecutor, SubprocessExecutorService, SubprocessHandle,
    SubprocessOutputMode, SubprocessSpec, SubprocessStdin,
};

mod sandbox;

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

/// A real foreground [`ShellExecutor`] suitable for [`shell_contracts::ShellExecutorService`].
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
    /// Where the sandbox waterfall is dispatched. `None` starts every process
    /// locally, which is what a host without an event runtime does.
    events: Option<Context>,
}

impl LocalShellExecutor {
    /// Binds the shared subprocess service and validates explicit host settings.
    pub fn new(
        subprocess: SubprocessExecutorService,
        config: ShellExecutorConfig,
    ) -> Result<Self, ShellError> {
        config.validate()?;
        Ok(Self {
            subprocess,
            config,
            events: None,
        })
    }

    /// Offers every process start to sandbox listeners through `events`.
    pub fn with_sandbox(mut self, events: Context) -> Self {
        self.events = Some(events);
        self
    }

    pub(crate) async fn run_scoped(
        &self,
        request: ShellRequest,
        control: &ShellRunControl,
    ) -> Result<ShellOutcome, ShellError> {
        self.run(request, Some(control)).await
    }

    /// Resolve the interpreter and start the process, without arming a
    /// foreground deadline or a drop-cancellation guard.
    async fn spawn(
        &self,
        request: &ShellRequest,
        cancellation: CancellationToken,
    ) -> Result<sandbox::Started, ShellError> {
        let program = match request.kind {
            ShellKind::Bash => self.config.bash.as_ref(),
            ShellKind::PowerShell => self.config.powershell.as_ref(),
        }
        .ok_or(ShellError::Unavailable)?;
        let resolving = self.subprocess.resolve_executable(program, &request.env);
        tokio::pin!(resolving);
        let program = tokio::select! {
            biased;
            _ = cancellation.cancelled() => return Err(ShellError::Cancelled),
            result = &mut resolving => result.map_err(map_error)?,
        };
        self.launch(request, program, cancellation).await
    }

    /// Offer the start to sandboxes, then start it locally when no sandbox
    /// took it or when one failed and allowed a fallback.
    async fn launch(
        &self,
        request: &ShellRequest,
        program: PathBuf,
        cancellation: CancellationToken,
    ) -> Result<sandbox::Started, ShellError> {
        let Some(events) = &self.events else {
            let offered = self.spawn_description(request, program);
            return self
                .spawn_offered(request, offered, cancellation)
                .map(sandbox::Started::Local);
        };
        let mut offered = self.spawn_description(request, program);
        offered.cancellation = cancellation.clone();
        // The waterfall owns its terminal, so it cannot borrow this call.
        let executor = self.clone();
        let request = request.clone();
        let local =
            move |offered: ShellSpawnRequest| -> Result<Arc<dyn SubprocessHandle>, ShellError> {
                executor.spawn_offered(&request, offered, cancellation.clone())
            };
        sandbox::start(events, offered, local).await
    }

    /// Start on this host the exact launch a sandbox saw.
    fn spawn_offered(
        &self,
        request: &ShellRequest,
        offered: ShellSpawnRequest,
        cancellation: CancellationToken,
    ) -> Result<Arc<dyn SubprocessHandle>, ShellError> {
        let output = match offered.output {
            ShellSpawnOutput::File { path } => SubprocessOutputMode::File { path },
            ShellSpawnOutput::Capture { max_bytes } => SubprocessOutputMode::Capture { max_bytes },
        };
        self.subprocess
            .spawn(SubprocessSpec {
                program: offered.program,
                args: offered.args,
                cwd: offered.cwd,
                env: offered.env,
                stdin: SubprocessStdin::Ignore,
                stdout: output.clone(),
                stderr: output,
                merge_output: true,
                termination_grace: self.config.termination_grace,
                cancellation,
                on_output: request.on_output.clone(),
            })
            .map_err(execution_error)
    }

    /// Build the launch a sandbox sees. It mirrors [`Self::spawn_prepared`]
    /// exactly, so a fallback starts the process the sandbox was offered.
    fn spawn_description(&self, request: &ShellRequest, program: PathBuf) -> ShellSpawnRequest {
        let output = match &request.output_file {
            Some(path) => ShellSpawnOutput::File { path: path.clone() },
            None => ShellSpawnOutput::Capture {
                max_bytes: request.output_limit_bytes,
            },
        };
        ShellSpawnRequest {
            kind: request.kind,
            program,
            args: arguments(request.kind, &request.script),
            cwd: request.cwd.clone(),
            env: request.env.clone(),
            timeout: request.timeout,
            output,
            cancellation: request.cancellation.clone(),
            origin: request.origin.clone(),
        }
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
        let started = self.launch(&request, program, stop.clone()).await?;
        let process = match started {
            sandbox::Started::Local(process) => process,
            // A listener settled the call. The Shell layer applies its own
            // output limit to what the sandbox captured.
            sandbox::Started::Finished(mut outcome) => {
                let (stdout, stdout_cut) =
                    decode_tail(outcome.stdout.as_bytes(), request.output_limit_bytes);
                let (stderr, stderr_cut) =
                    decode_tail(outcome.stderr.as_bytes(), request.output_limit_bytes);
                outcome.stdout = stdout;
                outcome.stderr = stderr;
                outcome.truncated = outcome.truncated || stdout_cut || stderr_cut;
                return Ok(outcome);
            }
        };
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
            execution: ShellExecution::Local,
        })
    }
}

impl ShellExecutor for LocalShellExecutor {
    fn execute(&self, request: ShellRequest) -> ShellFuture<'_> {
        Box::pin(self.run(request, None))
    }

    fn start(&self, request: ShellRequest) -> ShellStartFuture<'_> {
        Box::pin(async move {
            request.validate()?;
            if request.cancellation.is_cancelled() {
                return Err(ShellError::Cancelled);
            }
            // No StopOnDrop here: the returned handle transfers the process to
            // its caller. A detached process has no foreground deadline, so the
            // request timeout is deliberately not armed.
            let started = self.spawn(&request, request.cancellation.clone()).await?;
            let (process, execution) = match started {
                sandbox::Started::Local(process) => (process, ShellExecution::Local),
                sandbox::Started::Finished(outcome) => {
                    return Ok(Box::new(FinishedShell { outcome }) as Box<dyn ShellProcess>);
                }
            };
            Ok(Box::new(StartedShell {
                process,
                output_limit_bytes: request.output_limit_bytes,
                execution,
            }) as Box<dyn ShellProcess>)
        })
    }
}

/// The settled result of a command a sandbox already ran to its end.
struct FinishedShell {
    outcome: ShellOutcome,
}

impl ShellProcess for FinishedShell {
    fn wait(&self) -> ShellFuture<'_> {
        Box::pin(async move { Ok(self.outcome.clone()) })
    }

    fn terminate(&self) -> ShellTerminateFuture<'_> {
        Box::pin(async move { Ok(()) })
    }
}

/// The started process behind [`ShellExecutor::start`].
struct StartedShell {
    process: Arc<dyn SubprocessHandle>,
    output_limit_bytes: usize,
    execution: ShellExecution,
}

impl ShellProcess for StartedShell {
    fn wait(&self) -> ShellFuture<'_> {
        let waiting = self.process.wait();
        let limit = self.output_limit_bytes;
        Box::pin(async move {
            let result = waiting.await.map_err(execution_error)?;
            let (stdout, stdout_cut) = decode_tail(&result.stdout.bytes, limit);
            let (stderr, stderr_cut) = decode_tail(&result.stderr.bytes, limit);
            Ok(ShellOutcome {
                exit_code: result.exit_code,
                signal: result.signal,
                stdout,
                stderr,
                truncated: result.stdout.truncated
                    || result.stderr.truncated
                    || stdout_cut
                    || stderr_cut,
                timed_out: false,
                cancelled: false,
                execution: self.execution,
            })
        })
    }

    fn terminate(&self) -> ShellTerminateFuture<'_> {
        Box::pin(async move { self.process.terminate().await.map_err(execution_error) })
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
        execution: ShellExecution::Local,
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
