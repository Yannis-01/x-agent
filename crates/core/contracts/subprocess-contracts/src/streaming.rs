//! Long-lived, bidirectional streaming process port.
//!
//! [`crate::SubprocessExecutor`] is a one-shot batch port: it feeds standard
//! input, waits for exit and collects output. Some processes must stay open
//! across many requests while the caller reads stdout/stderr and writes stdin.
//! This module defines that port without exposing a concrete process API.

use std::{ffi::OsString, future::Future, io, path::PathBuf, pin::Pin};
use tokio::io::{AsyncRead, AsyncWrite};

use crate::SubprocessEnvironment;

/// The command of a long-lived process.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StreamingProcessSpec {
    /// An absolute local executable path.
    pub program: PathBuf,
    /// Command-line arguments.
    pub args: Vec<OsString>,
    /// The working directory of the process.
    pub cwd: PathBuf,
    /// Explicit environment entries; `None` removes an inherited key.
    pub env: SubprocessEnvironment,
}

impl StreamingProcessSpec {
    /// Reject a request no local process provider could start.
    pub fn validate(&self) -> Result<(), StreamingProcessError> {
        if !self.program.is_absolute() {
            return Err(StreamingProcessError::InvalidSpec {
                detail: "program must be an absolute resolved executable".into(),
            });
        }
        if !self.cwd.is_absolute() {
            return Err(StreamingProcessError::InvalidSpec {
                detail: "cwd must be absolute".into(),
            });
        }
        Ok(())
    }
}

/// The standard input of a started process.
pub type StreamingStdin = Pin<Box<dyn AsyncWrite + Send>>;
/// The standard output of a started process.
pub type StreamingStdout = Pin<Box<dyn AsyncRead + Send>>;
/// The standard error of a started process.
pub type StreamingStderr = Pin<Box<dyn AsyncRead + Send>>;

/// The open pipes of a started process.
pub struct StreamingPipes {
    /// The process's standard input.
    pub stdin: StreamingStdin,
    /// The process's standard output.
    pub stdout: StreamingStdout,
    /// The process's standard error; the provider may not retain it.
    pub stderr: Option<StreamingStderr>,
}

impl std::fmt::Debug for StreamingPipes {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("StreamingPipes")
            .field("stderr", &self.stderr.is_some())
            .finish_non_exhaustive()
    }
}

/// How a streaming process ended.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StreamingExit {
    /// The exit code, when the process exited normally.
    pub exit_code: Option<i32>,
    /// The terminating signal, when the platform reports one.
    pub signal: Option<String>,
}

/// Why a streaming process operation failed.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum StreamingProcessError {
    #[error("invalid streaming process specification: {detail}")]
    InvalidSpec { detail: String },
    #[error("subprocess spawn failed: {kind:?}")]
    Spawn {
        kind: io::ErrorKind,
        raw_os_error: Option<i32>,
    },
    #[error("subprocess wait failed: {kind:?}")]
    Wait { kind: io::ErrorKind },
    #[error("subprocess termination failed: {kind:?}")]
    Terminate { kind: io::ErrorKind },
    #[error("streaming process provider is unavailable")]
    Unavailable,
}

/// The future of a streaming process operation.
pub type StreamingFuture<'a, T> =
    Pin<Box<dyn Future<Output = Result<T, StreamingProcessError>> + Send + 'a>>;

/// One started long-lived process. Wait and terminate are both idempotent.
pub trait StreamingProcess: Send + 'static {
    /// Take the open pipes. Returns `None` after the first call.
    fn take_pipes(&mut self) -> Option<StreamingPipes>;
    /// Wait for the process to exit and return its status.
    fn wait(&self) -> StreamingFuture<'_, StreamingExit>;
    /// Terminate the process and return its confirmed status.
    fn terminate(&self) -> StreamingFuture<'_, StreamingExit>;
}

/// The port that starts long-lived streaming processes.
pub trait StreamingProcessLauncher: Send + Sync + 'static {
    /// Start a process with piped standard IO. An error means nothing was started.
    fn start(&self, spec: StreamingProcessSpec) -> StreamingFuture<'_, Box<dyn StreamingProcess>>;
}
