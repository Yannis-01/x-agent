//! Shell execution seam layered over `SubprocessExecutor` implementations.

use core_contracts::CancellationToken;
use std::sync::Arc;
use std::{
    collections::BTreeMap, ffi::OsString, future::Future, path::PathBuf, pin::Pin, time::Duration,
};

/// Correlation of one shell call, handed to every provider that starts it.
///
/// The fields identify the call for logs, accounting and sandbox routing. They
/// are supplied by the trusted runtime, never by model arguments.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ShellCallOrigin {
    pub session_id: Option<String>,
    pub turn_id: Option<String>,
    pub tool_call_id: Option<String>,
    /// The registry's job id once the call has been registered as a
    /// background task; `None` for a foreground call.
    pub job_id: Option<String>,
}

/// How the process of one shell call was started.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShellExecution {
    /// No sandbox took the call; the local host started the process.
    #[default]
    Local,
    /// A sandbox answered the spawn event with a process of its own.
    Confined,
    /// A sandbox failed and allowed the local host to start the process.
    Fallback,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ShellKind {
    Bash,
    PowerShell,
}

#[derive(Clone)]
pub struct ShellRequest {
    pub kind: ShellKind,
    pub script: String,
    /// Correlation of the call that produced this request.
    pub origin: ShellCallOrigin,
    pub cwd: PathBuf,
    pub env: BTreeMap<OsString, Option<OsString>>,
    pub timeout: Option<Duration>,
    pub output_limit_bytes: usize,
    /// Append both output streams to this existing-or-creatable file instead of
    /// retaining them in memory. The foreground `execute` projection then
    /// reports empty streams; only a background producer that owns the file
    /// should request this.
    pub output_file: Option<PathBuf>,
    /// Called with each chunk of merged output as it arrives, while the process
    /// is still running. The provider invokes it from its reader task; callbacks
    /// must be quick and must not block. The final outcome is unaffected.
    pub on_output: Option<Arc<dyn Fn(&[u8]) + Send + Sync>>,
    pub cancellation: CancellationToken,
}

impl ShellRequest {
    pub fn validate(&self) -> Result<(), ShellError> {
        if !self.cwd.is_absolute() {
            return Err(ShellError::InvalidRequest {
                detail: "cwd must be absolute".into(),
            });
        }
        if self.script.chars().take(10_001).count() > 10_000 {
            return Err(ShellError::InvalidRequest {
                detail: "script exceeds the 10,000 character limit".into(),
            });
        }
        if self.output_limit_bytes == 0 {
            return Err(ShellError::InvalidRequest {
                detail: "output_limit_bytes must be positive".into(),
            });
        }
        if self.timeout.is_some_and(|timeout| timeout.is_zero()) {
            return Err(ShellError::InvalidRequest {
                detail: "timeout must be positive when supplied".into(),
            });
        }
        if self
            .output_file
            .as_ref()
            .is_some_and(|path| !path.is_absolute())
        {
            return Err(ShellError::InvalidRequest {
                detail: "output_file must be absolute when supplied".into(),
            });
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ShellOutcome {
    pub exit_code: Option<i32>,
    pub signal: Option<String>,
    pub stdout: String,
    pub stderr: String,
    pub truncated: bool,
    pub timed_out: bool,
    pub cancelled: bool,
    /// How the process of this call was started.
    pub execution: ShellExecution,
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ShellError {
    #[error("invalid shell request: {detail}")]
    InvalidRequest { detail: String },
    #[error("requested shell is unavailable")]
    Unavailable,
    #[error("shell execution was cancelled")]
    Cancelled,
    #[error("shell execution failed: {detail}")]
    Execution { detail: String },
    #[error("this shell provider cannot start a detached process")]
    Unsupported,
    /// The sandbox that took this call failed and did not allow a local
    /// fallback. `detail` is the sandbox's own failure description.
    #[error("shell execution was rejected by the sandbox: {detail}")]
    SandboxRejected { detail: String },
}

/// What a process needs in order to start, exactly as the Shell layer would
/// have started it locally.
///
/// Nothing here is derived from sandbox configuration: it is the launch the
/// caller asked for, so a sandbox can run the same process elsewhere and a
/// fallback can start the identical one here.
///
/// A shell call has no standard input, so the launch carries none.
#[derive(Clone)]
pub struct ShellSpawnRequest {
    pub kind: ShellKind,
    /// The interpreter the local host resolved for this request.
    pub program: PathBuf,
    /// The interpreter arguments, with the caller's script as one of them.
    pub args: Vec<OsString>,
    pub cwd: PathBuf,
    /// Explicit entries over the provider's scrubbed ambient environment;
    /// `None` removes an ambient key.
    pub env: BTreeMap<OsString, Option<OsString>>,
    /// The foreground deadline, or `None` for a call that has no deadline
    /// because a background registry owns its lifetime.
    pub timeout: Option<Duration>,
    /// Where merged output goes and how much of it may be retained.
    pub output: ShellSpawnOutput,
    /// Requests termination of the whole process tree. It is signalled when
    /// the caller cancels, when the foreground deadline passes, and when a
    /// background task is stopped.
    pub cancellation: CancellationToken,
    pub origin: ShellCallOrigin,
}

/// Output wiring of a [`ShellSpawnRequest`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ShellSpawnOutput {
    /// Retain the tail in memory, bounded by `max_bytes`.
    Capture { max_bytes: usize },
    /// Append merged output to this file. With a local process the bytes go
    /// straight into it; a sandbox that returns a handle must make the bytes
    /// land in this same file, because the job registry and `TaskOutput`
    /// read the file, not the handle.
    File { path: PathBuf },
}

/// One started sandbox process. It has the same wait and termination duties
/// as a locally started one.
pub trait SandboxProcess: Send + Sync + 'static {
    /// Resolves when the process exits, with the same classification a local
    /// run reports. Idempotent: every caller observes the same settled outcome.
    fn wait(&self) -> ShellFuture<'_>;
    /// Requests termination of the whole process tree and waits for the exit
    /// receipt. Idempotent; a process that already finished is a no-op.
    fn terminate(&self) -> ShellTerminateFuture<'_>;
}

/// The value a sandbox returns in place of a locally started process.
///
/// A sandbox answers with a process only when it really started one. A call
/// that did not start, for any reason including a sandbox-side timeout or
/// cancellation, is a [`ShellSandboxReturn::Failure`].
#[derive(Clone)]
pub enum ShellSandboxReturn {
    /// The sandbox started the process itself.
    Handle(Arc<dyn SandboxProcess>),
    /// The sandbox failed to run the call. `fallback` is the sandbox's own
    /// decision: when `true` the Shell layer starts the identical process
    /// locally; when `false` the call fails and nothing else runs.
    Failure { fallback: bool, detail: String },
}

/// Offers every shell process start, foreground or background, to sandboxes.
///
/// The terminal of the waterfall is the local start. A listener either lets the
/// call reach it (`next.run(args)`) or returns one of the other values in
/// [`ShellSandboxReturn`]. The Shell layer reads no sandbox configuration.
#[derive(Clone, Copy, Debug)]
pub struct ShellSpawnEvent;

impl cordis_rs::Event for ShellSpawnEvent {
    const NAME: &'static str = "codeagent.shell.spawn";
    type Args = ShellSpawnRequest;
    type Output = ShellSandboxReturn;
}

pub type ShellFuture<'a> =
    Pin<Box<dyn Future<Output = Result<ShellOutcome, ShellError>> + Send + 'a>>;
pub type ShellTerminateFuture<'a> =
    Pin<Box<dyn Future<Output = Result<(), ShellError>> + Send + 'a>>;
pub type ShellStartFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Box<dyn ShellProcess>, ShellError>> + Send + 'a>>;

/// One started shell process that outlives the call that started it.
///
/// This is the handle a background producer registers with a job registry: the
/// registry owns waiting and termination, so the handle deliberately has no
/// drop-cancellation. Dropping it without a registry leaves the process running
/// under the subprocess host's own ownership.
pub trait ShellProcess: Send + Sync + 'static {
    /// Resolves when the process exits, with the same classification `execute`
    /// reports. Idempotent: every caller observes the same settled outcome.
    fn wait(&self) -> ShellFuture<'_>;
    /// Requests termination of the whole process tree and waits for the exit
    /// receipt. Idempotent; a process that already finished is a no-op.
    fn terminate(&self) -> ShellTerminateFuture<'_>;
}

/// Shell tools depend on this L0 trait; its provider owns subprocess translation.
pub trait ShellExecutor: Send + Sync + 'static {
    /// Run to completion, bounded by the request timeout and cancellation.
    fn execute(&self, request: ShellRequest) -> ShellFuture<'_>;

    /// Start the process and return its handle without waiting for it.
    ///
    /// `request.timeout` is ignored: a detached process has no foreground
    /// deadline, and its lifetime belongs to whoever holds the handle.
    /// `request.cancellation` still applies to start-up only. Providers that
    /// cannot detach report [`ShellError::Unsupported`] by default.
    fn start(&self, _request: ShellRequest) -> ShellStartFuture<'_> {
        Box::pin(async move { Err(ShellError::Unsupported) })
    }
}
