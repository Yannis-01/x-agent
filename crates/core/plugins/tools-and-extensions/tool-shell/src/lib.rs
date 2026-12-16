//! Foreground shell tools: Bash/PowerShell execution over the shared Subprocess port.
//!
//! This crate owns interpreter selection, bounded output merging, deadline and
//! cancellation translation, and the two Cordis adapters that publish the Shell
//! service and register the foreground tools on the shared Tool runtime. It never
//! creates an OS process directly; native ownership and release stay with the
//! Subprocess host. Background jobs, login snapshots and command safety analysis
//! are out of scope.

mod bash;
mod foreground;
mod powershell;
mod shell;

mod descriptor;
mod plugin;

pub use bash::{BASH_DEFAULT_TIMEOUT_MS, BASH_MAX_TIMEOUT_MS, BASH_TOOL_NAME};
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use foreground::ShellForegroundOptions;
pub use plugin::factory::{Activation, Factory};
pub use plugin::{
    ShellExecutorPlugin, ShellExecutorPluginConfig, ShellForegroundConfig, ShellForegroundPlugin,
    ShellForegroundPluginError, ShellToolConfig, ToolShellConfig, ToolShellPlugin,
    ToolShellPluginError, bash_rewriter, powershell_rewriter,
};
pub use powershell::{
    POWERSHELL_DEFAULT_TIMEOUT_MS, POWERSHELL_MAX_TIMEOUT_MS, POWERSHELL_TOOL_NAME,
    PowerShellEdition,
};
pub use shell::{LocalShellExecutor, ShellExecutorConfig};
