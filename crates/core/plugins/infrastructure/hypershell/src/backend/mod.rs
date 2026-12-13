//! One sandbox program behind a common interface.
//!
//! A backend knows its own program: whether it is installed, which requests it
//! refuses and how to start a command in it. It never decides anything for the
//! caller; the runtime picks a backend and the caller decides what to drop.

pub mod hypershell;
pub mod wrsb;

use sandbox_execution_contracts::{
    Implementation, Mode, SandboxProcess, SandboxRunRequest, SandboxStartError, SandboxUnavailable,
    mode_for_request,
};
use std::{future::Future, pin::Pin, sync::Arc};

/// The future of a start: the started process, or proof it never started.
pub type StartFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Box<dyn SandboxProcess>, SandboxStartError>> + Send + 'a>>;

/// One sandbox program the runtime can drive.
pub trait SandboxBackend: Send + Sync {
    /// Which implementation this backend drives.
    fn implementation(&self) -> Implementation;
    /// Whether the program can run on this machine at all.
    fn installed(&self) -> Result<(), SandboxUnavailable>;
    /// Whether the program refuses `request` outright, whatever is dropped.
    fn accepts(&self, request: &SandboxRunRequest) -> Result<(), SandboxUnavailable>;
    /// Whether a WinRestricted mode can be used on this machine.
    fn mode_available(&self, mode: Mode) -> bool {
        let _ = mode;
        true
    }
    /// Start the command. An error means the command was not started.
    fn run(&self, request: Arc<SandboxRunRequest>) -> StartFuture<'_>;
}

/// The WinRestricted mode `request` runs in on this backend: the mode its
/// restrictions need when that is available, otherwise Unelevated.
pub fn effective_mode(backend: &dyn SandboxBackend, request: &SandboxRunRequest) -> Mode {
    mode_for_request(
        request,
        backend.mode_available(sandbox_execution_contracts::required_mode(
            &request.restrictions,
        )),
    )
    .unwrap_or(Mode::Unelevated)
}

/// Turn an internal failure into the contract's "not started" error.
pub fn start_error(context: &str, error: impl std::fmt::Display) -> SandboxStartError {
    SandboxStartError::Start(format!("{context}: {error}"))
}

/// A backend shared by the runtime.
pub type SharedBackend = Arc<dyn SandboxBackend>;