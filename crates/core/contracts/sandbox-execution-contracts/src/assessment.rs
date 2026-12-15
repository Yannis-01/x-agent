//! What the sandbox reports before running, and what the caller answers.

use crate::{Implementation, Mode, RestrictionKind};

/// The sandbox's findings for one request. It states facts only; every choice
/// belongs to the caller.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SandboxAssessment {
    /// The implementation that would run the command on this machine.
    pub implementation: Implementation,
    /// The WinRestricted mode the restrictions need. `None` for HyperShell.
    pub required_mode: Option<Mode>,
    /// Whether that mode can be used on this machine.
    pub required_mode_available: bool,
    /// The requested restrictions the implementation and mode cannot enforce.
    pub unsupported: Vec<RestrictionKind>,
}

/// Why no sandbox on this machine can take the request.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SandboxUnavailable {
    #[error("no sandbox program is installed")]
    NotInstalled,
    #[error("the sandbox cannot run on this system")]
    UnsupportedSystem,
    #[error("the sandbox service failed to start")]
    StartFailed,
    #[error("the sandbox can start this program only in its {0} mode, which is not set up on this machine")]
    ModeUnavailable(Mode),
    #[error("the request is not valid: {0}")]
    InvalidRequest(String),
}

/// The caller's answer to a [`SandboxAssessment`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SandboxDecision {
    /// Run the command in the sandbox.
    pub proceed: bool,
    /// Restrictions the caller agrees to drop because they cannot be enforced.
    pub dropped: Vec<RestrictionKind>,
}

impl SandboxDecision {
    /// Run without dropping anything.
    pub fn run() -> Self {
        Self {
            proceed: true,
            dropped: Vec::new(),
        }
    }
    /// Do not run the command in the sandbox.
    pub fn decline() -> Self {
        Self {
            proceed: false,
            dropped: Vec::new(),
        }
    }
}

/// Why a command could not be started. The command has not run in every case.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SandboxStartError {
    #[error("the sandbox is busy; no command was started")]
    Busy,
    /// The mode the program can only start in turned out to be unavailable
    /// when the sandbox was asked to start it. No command was started.
    #[error("the sandbox can start this program only in its {0} mode, which is not set up on this machine")]
    ModeUnavailable(Mode),
    #[error("the sandbox rejected the request: {0}")]
    Rejected(String),
    #[error("the sandbox failed to start the command: {0}")]
    Start(String),
}
