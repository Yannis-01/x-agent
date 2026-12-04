//! Shell execution seam layered over `SubprocessExecutor` implementations.

use core_contracts::CancellationToken;
use std::{
    collections::BTreeMap, ffi::OsString, future::Future, path::PathBuf, pin::Pin, time::Duration,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ShellKind {
    Bash,
    PowerShell,
}

#[derive(Clone, Debug)]
pub struct ShellRequest {
    pub kind: ShellKind,
    pub script: String,
    pub cwd: PathBuf,
    pub env: BTreeMap<OsString, Option<OsString>>,
    pub timeout: Option<Duration>,
    pub output_limit_bytes: usize,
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
}

pub type ShellFuture<'a> =
    Pin<Box<dyn Future<Output = Result<ShellOutcome, ShellError>> + Send + 'a>>;

/// Shell tools depend on this L0 trait; its provider owns subprocess translation.
pub trait ShellExecutor: Send + Sync + 'static {
    fn execute(&self, request: ShellRequest) -> ShellFuture<'_>;
}
