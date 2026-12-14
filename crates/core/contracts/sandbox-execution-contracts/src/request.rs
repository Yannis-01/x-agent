//! The backend-neutral description of one sandboxed run.

use core_contracts::CancellationToken;
use std::{collections::BTreeMap, ffi::OsString, path::PathBuf, time::Duration};

/// One command to run under `restrictions`.
#[derive(Clone, Debug)]
pub struct SandboxRunRequest {
    /// The program and its arguments. `argv[0]` is an absolute local executable path.
    pub argv: Vec<OsString>,
    /// The tool that starts the command.
    pub tool: CommandTool,
    /// The working directory of the command.
    pub cwd: PathBuf,
    /// Explicit environment entries; `None` removes an inherited key.
    pub env: BTreeMap<OsString, Option<OsString>>,
    /// Standard input handed to the command before its input is closed.
    pub stdin: Option<Vec<u8>>,
    /// How long the command may run.
    pub timeout: Option<Duration>,
    /// Combined standard output and standard error the command may produce.
    pub max_output_bytes: u64,
    /// What the command must not be able to do.
    pub restrictions: Restrictions,
    /// Termination is requested when this token is cancelled.
    pub cancellation: CancellationToken,
    /// A folder the sandbox may write its audit log to; `None` writes no file.
    /// It only decides whether a local file appears, never what is reported back.
    pub audit_log_directory: Option<PathBuf>,
    /// The command outlives the call that started it. Such a command has no
    /// timeout of its own; whoever owns it stops it.
    pub background: bool,
}

/// The tool that starts a command.
///
/// Git Bash depends on the Cygwin/MSYS2 runtime, which WinRestrictedSandbox
/// can start only in its Elevated mode. PowerShell and other native Windows
/// programs start in either mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CommandTool {
    Bash,
    #[default]
    PowerShell,
}

/// Everything the sandbox is asked to enforce for one run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Restrictions {
    pub filesystem: FileRestrictions,
    pub network: NetworkRestrictions,
}

/// File system boundaries. Denials always win over grants.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileRestrictions {
    /// Paths the command may read but not write.
    pub read_only: Vec<PathBuf>,
    /// Paths the command may read and write.
    pub read_write: Vec<PathBuf>,
    /// Paths the command may not read.
    pub deny_read: Vec<PathBuf>,
    /// Paths the command may not write. No setting produces this today; it is
    /// kept so a later rule source can use it without changing the contract.
    pub deny_write: Vec<PathBuf>,
}

/// Network boundaries.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NetworkRestrictions {
    /// The command may not use the network at all.
    pub blocked: bool,
    /// When `blocked` is false and this is non-empty, only these hosts may be reached.
    pub allowed_hosts: Vec<String>,
}

impl NetworkRestrictions {
    /// The command may reach any host.
    pub fn unrestricted() -> Self {
        Self::default()
    }
    /// The command may not use the network.
    pub fn offline() -> Self {
        Self {
            blocked: true,
            allowed_hosts: Vec::new(),
        }
    }
    /// The command may reach `allowed_hosts` only.
    pub fn allowlist(allowed_hosts: Vec<String>) -> Self {
        Self {
            blocked: false,
            allowed_hosts,
        }
    }
}

/// Why a request cannot be given to a sandbox.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum InvalidRunRequest {
    #[error("argv must name a program")]
    MissingProgram,
    #[error("argv[0] must be an absolute local executable path")]
    RelativeProgram,
    #[error("cwd must be absolute")]
    RelativeCwd,
    #[error("max_output_bytes must be positive")]
    ZeroOutputLimit,
    #[error("timeout must be positive when supplied")]
    ZeroTimeout,
}

impl SandboxRunRequest {
    /// Reject a request no sandbox could run.
    pub fn validate(&self) -> Result<(), InvalidRunRequest> {
        let program = self
            .argv
            .first()
            .ok_or(InvalidRunRequest::MissingProgram)?;
        if !PathBuf::from(program).is_absolute() {
            return Err(InvalidRunRequest::RelativeProgram);
        }
        if !self.cwd.is_absolute() {
            return Err(InvalidRunRequest::RelativeCwd);
        }
        if self.max_output_bytes == 0 {
            return Err(InvalidRunRequest::ZeroOutputLimit);
        }
        if self.timeout.is_some_and(|timeout| timeout.is_zero()) {
            return Err(InvalidRunRequest::ZeroTimeout);
        }
        Ok(())
    }
}
