//! Where the sandbox programs and their state live.
//!
//! The kernel and each sandbox are separate executables. Both sandboxes sit in
//! a `sandbox` folder next to the kernel, so their locations are fixed
//! relative paths and no installer has to tell the program where they are.

use std::path::{Path, PathBuf};

/// The sandbox programs of this installation and where they keep state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SandboxLayout {
    kernel_directory: PathBuf,
    state_directory: PathBuf,
}

impl SandboxLayout {
    /// Derive the layout from the kernel's own location.
    pub fn detect() -> std::io::Result<Self> {
        let kernel = std::env::current_exe()?;
        let kernel_directory = kernel
            .parent()
            .ok_or_else(|| std::io::Error::other("the kernel executable has no parent directory"))?
            .to_path_buf();
        Ok(Self::new(kernel_directory, default_state_directory()))
    }

    /// A layout with explicit locations, for hosts that install elsewhere.
    pub fn new(kernel_directory: PathBuf, state_directory: PathBuf) -> Self {
        Self {
            kernel_directory,
            state_directory,
        }
    }

    /// The folder that holds exactly the two sandbox programs.
    pub fn programs_directory(&self) -> PathBuf {
        self.kernel_directory.join("sandbox")
    }

    /// The HyperShell program.
    pub fn hypershell(&self) -> PathBuf {
        #[cfg(windows)]
        let name = "hypershell.exe";
        #[cfg(not(windows))]
        let name = "hypershell";
        self.programs_directory().join(name)
    }

    /// The WinRestrictedSandbox program.
    pub fn win_restricted(&self) -> PathBuf {
        #[cfg(windows)]
        let name = "wrsb.exe";
        #[cfg(not(windows))]
        let name = "wrsb";
        self.programs_directory().join(name)
    }

    /// Where WinRestrictedSandbox keeps its own run records.
    pub fn state_directory(&self) -> &Path {
        &self.state_directory
    }
}

/// `%LOCALAPPDATA%\CodeAgent\sandbox-state`, the folder the uninstaller uses.
#[cfg(windows)]
fn default_state_directory() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .map(|root| root.join("CodeAgent").join("sandbox-state"))
        .unwrap_or_else(std::env::temp_dir)
}

#[cfg(not(windows))]
fn default_state_directory() -> PathBuf {
    std::env::temp_dir().join("codeagent-sandbox-state")
}