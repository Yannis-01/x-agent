//! Bash definition for the explicitly background-disabled foreground assembly.
use crate::foreground::ShellForegroundOptions;
use cordis_plugin_sdk::GenerationCancellation;
use serde_json::Value;
use shell_contracts::{ShellExecutorService, ShellKind};
use std::sync::Arc;
use tool_execution_contracts::{
    ToolCapability, ToolDefinition, ToolInputRewriteRegistration, ToolRuntimeError,
};
pub const BASH_TOOL_NAME: &str = "Bash";
pub const BASH_DEFAULT_TIMEOUT_MS: u64 = 120_000;
pub const BASH_MAX_TIMEOUT_MS: u64 = 600_000;
pub(crate) fn prepare(background_available: bool, value: Value) -> Result<Value, ToolRuntimeError> {
    crate::foreground::prepare(ShellKind::Bash, background_available, value)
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
            ShellKind::Bash,
            "Run a Bash command in the trusted working directory. Commands are limited to 10000 Unicode scalar values. timeout is milliseconds (default 120000, maximum 600000). Set run_in_background=true to start the command as a background task and receive its task ID; use TaskOutput to read its output and TaskStop to stop it. Sandbox overrides are unavailable in this assembly.",
        ),
        options,
        shell,
        jobs,
        generation,
        capabilities,
        rewrite,
    )
}
