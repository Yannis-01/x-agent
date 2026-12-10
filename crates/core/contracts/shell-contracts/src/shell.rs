//! Shell execution seam layered over `SubprocessExecutor` implementations.

use core_contracts::CancellationToken;
use std::sync::Arc;
use std::{
    collections::BTreeMap, ffi::OsString, future::Future, path::PathBuf, pin::Pin, time::Duration,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ShellKind {
    Bash,
    PowerShell,
}

#[derive(Clone)]
pub struct ShellRequest {
    pub kind: ShellKind,
    pub script: String,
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
