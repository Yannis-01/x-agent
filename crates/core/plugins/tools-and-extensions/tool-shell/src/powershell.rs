//! PowerShell definition for the explicitly background-disabled foreground assembly.
use crate::foreground::ShellForegroundOptions;
use cordis_plugin_sdk::GenerationCancellation;
use serde_json::Value;
use shell_contracts::{ShellExecutorService, ShellKind};
use std::sync::Arc;
use tool_execution_contracts::{
    ToolCapability, ToolDefinition, ToolInputRewriteRegistration, ToolRuntimeError,
};
pub const POWERSHELL_TOOL_NAME: &str = "PowerShell";
pub const POWERSHELL_DEFAULT_TIMEOUT_MS: u64 = 120_000;
pub const POWERSHELL_MAX_TIMEOUT_MS: u64 = 600_000;
pub(crate) fn prepare(background_available: bool, value: Value) -> Result<Value, ToolRuntimeError> {
    crate::foreground::prepare(ShellKind::PowerShell, background_available, value)
}
pub(crate) fn definition(
    options: Arc<ShellForegroundOptions>,
    shell: Arc<ShellExecutorService>,
    jobs: Option<Arc<dyn task_jobs_contracts::TaskJobs>>,
    generation: GenerationCancellation,
    capabilities: Vec<ToolCapability>,
    rewrite: ToolInputRewriteRegistration,
) -> Result<ToolDefinition, ToolRuntimeError> {
    crate::foreground::definition(
        (
            ShellKind::PowerShell,
            "Run a PowerShell script in the foreground in the trusted working directory. Commands are limited to 10000 Unicode scalar values. timeout is milliseconds (default 120000, maximum 600000). Results report the PowerShell interpreter process exit code. Background execution and sandbox overrides are unavailable in this assembly.",
        ),
        options,
        shell,
        jobs,
        generation,
        capabilities,
        rewrite,
    )
}
