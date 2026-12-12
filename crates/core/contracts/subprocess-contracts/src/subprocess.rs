//! Provider-neutral subprocess execution contract.

pub use core_contracts::CancellationToken;
use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    future::Future,
    path::PathBuf,
    pin::Pin,
    sync::Arc,
    time::Duration,
};

pub type SubprocessEnvironment = BTreeMap<OsString, Option<OsString>>;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SubprocessStdin {
    Ignore,
    Bytes(Vec<u8>),
    /// Best-effort payload: a range that closes its input before reading everything is a normal
    /// exit, not a failed wait. Used by handlers that must preserve the child's own exit status.
    BytesIgnoringClosedInput(Vec<u8>),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SubprocessOutputMode {
    Inherit,
    /// Retain the tail in memory, bounded by `max_bytes`.
    Capture {
        max_bytes: usize,
    },
    /// Append the stream straight to a file on disk. Bytes never pass through
    /// the parent, so an unbounded producer cannot grow host memory; the
    /// resulting `CapturedStream` is empty and reports no byte total.
    File {
        path: PathBuf,
    },
}

#[derive(Clone)]
pub struct SubprocessSpec {
    /// Must be an absolute path returned by `resolve_executable`.
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub cwd: PathBuf,
    /// Explicit entries override the provider's scrubbed ambient environment;
    /// `None` removes an ambient key.
    pub env: SubprocessEnvironment,
    pub stdin: SubprocessStdin,
    pub stdout: SubprocessOutputMode,
    pub stderr: SubprocessOutputMode,
    /// When true, stderr is redirected into stdout with provider-observed ordering.
    pub merge_output: bool,
    pub termination_grace: Duration,
    /// Provider termination is triggered when this shared caller token is cancelled.
    pub cancellation: CancellationToken,
    /// Observes captured output while the child runs. The provider calls it from
    /// its reader task with each chunk read from a captured stream; callbacks
    /// must be quick and must not block. It never changes the captured result.
    /// `Inherit` and `File` streams are not observed.
    pub on_output: Option<Arc<dyn Fn(&[u8]) + Send + Sync>>,
}

impl SubprocessSpec {
    pub fn validate(&self) -> Result<(), SubprocessError> {
        if !self.program.is_absolute() {
            return Err(SubprocessError::InvalidSpec {
                detail: "program must be an absolute resolved executable".into(),
            });
        }
        if !self.cwd.is_absolute() {
            return Err(SubprocessError::InvalidSpec {
                detail: "cwd must be absolute".into(),
            });
        }
        if self.termination_grace.is_zero() {
            return Err(SubprocessError::InvalidSpec {
                detail: "termination_grace must be positive".into(),
            });
        }
        if self.cancellation.is_cancelled() {
            return Err(SubprocessError::Cancelled);
        }
        for mode in [&self.stdout, &self.stderr] {
            match mode {
                SubprocessOutputMode::Capture { max_bytes: 0 } => {
                    return Err(SubprocessError::InvalidSpec {
                        detail: "capture limits must be positive".into(),
                    });
                }
                SubprocessOutputMode::File { path } if !path.is_absolute() => {
                    return Err(SubprocessError::InvalidSpec {
                        detail: "output file paths must be absolute".into(),
                    });
                }
                _ => {}
            }
        }
        // A file on stderr alone has no supported wiring: stderr is either
        // merged into the stdout file or captured/inherited on its own.
        if matches!(self.stderr, SubprocessOutputMode::File { .. })
            && (!self.merge_output || !matches!(self.stdout, SubprocessOutputMode::File { .. }))
        {
            return Err(SubprocessError::InvalidSpec {
                detail: "a stderr output file requires stdout to be a file with merged output"
                    .into(),
            });
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CapturedStream {
    /// The retained tail when `truncated` is true.
    pub bytes: Vec<u8>,
    pub truncated: bool,
    pub total_bytes: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SubprocessOutcome {
    pub exit_code: Option<i32>,
    pub signal: Option<String>,
    pub stdout: CapturedStream,
    pub stderr: CapturedStream,
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum SubprocessError {
    #[error("invalid subprocess specification: {detail}")]
    InvalidSpec { detail: String },
    #[error("executable was not found: {command}")]
    ExecutableNotFound { command: String },
    #[error("subprocess spawn failed: {detail}")]
    Spawn { detail: String },
    #[error("subprocess wait failed: {detail}")]
    Wait { detail: String },
    #[error("subprocess termination failed: {detail}")]
    Terminate { detail: String },
    #[error("subprocess operation was cancelled")]
    Cancelled,
    #[error("subprocess provider is unavailable")]
    Unavailable,
}

pub type SubprocessFuture<'a, T> =
    Pin<Box<dyn Future<Output = Result<T, SubprocessError>> + Send + 'a>>;

/// One provider-owned process range. Wait and terminate are both idempotent.
/// Successful receipts confirm exit of that range and release of its local IO.
/// An error settles the operation; it is not a quiescence receipt. The provider
/// must retain unconfirmed resources under an explicit owner, and retirement
/// must report that failure. A confirmed release may still retain an operation
/// error, so callers must not equate every error with an occupied resource slot.
pub trait SubprocessHandle: Send + Sync + 'static {
    fn wait(&self) -> SubprocessFuture<'_, SubprocessOutcome>;
    fn terminate(&self) -> SubprocessFuture<'_, ()>;
}

/// The only process-creation seam used by tools and shell implementations.
pub trait SubprocessExecutor: Send + Sync + 'static {
    fn resolve_executable<'a>(
        &'a self,
        command: &'a OsStr,
        env: &'a SubprocessEnvironment,
    ) -> SubprocessFuture<'a, PathBuf>;

    fn spawn(&self, spec: SubprocessSpec) -> Result<Arc<dyn SubprocessHandle>, SubprocessError>;
}
