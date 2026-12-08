//! The foreground shell tools as one Cordis plugin. Each selected shell
//! installs its own rewriter inside this generation, then requires the exact
//! receipt it produced.
use crate::{ShellForegroundOptions, bash, powershell};
use codeagent_plugin_tool_runtime::{ToolInputRewriterConfig, ToolInputRewriterPlugin};
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, ResourceError};
use shell_contracts::{ShellExecutorService, ShellKind};
use std::sync::Arc;
use task_jobs_contracts::TaskJobs;
use tool_execution_contracts::{
    ScopeKey, ToolCapability, ToolCatalog, ToolInputRewriter, ToolPolicyId,
    ToolRegistrationOptions, ToolRuntimeError, ToolRuntimeService,
};

/// One shell the deployment makes available.
#[derive(Clone)]
pub struct ShellToolConfig {
    pub kind: ShellKind,
    pub registration: ToolRegistrationOptions,
    pub required_capabilities: Vec<ToolCapability>,
    pub options: ShellForegroundOptions,
    /// The task registry used for `run_in_background`; `None` rejects that flag.
    pub jobs: Option<Arc<dyn TaskJobs>>,
    /// Before policies owned by the host; every listed identity must be
    /// present and evaluated before dispatch.
    pub required_before: Vec<ToolPolicyId>,
}

/// Trusted assembly of the foreground shell tools.
#[derive(Clone)]
pub struct ToolShellConfig {
    pub scope: ScopeKey,
    pub shells: Vec<ShellToolConfig>,
}

pub struct ToolShellPlugin;

#[derive(Debug, thiserror::Error)]
pub enum ToolShellPluginError {
    #[error(transparent)]
    Dependency(#[from] cordis_plugin_sdk::ServiceLookupError),
    #[error(transparent)]
    Runtime(#[from] ToolRuntimeError),
    #[error(transparent)]
    Installer(#[from] codeagent_plugin_tool_runtime::ToolRuntimeProviderError),
    #[error(transparent)]
    Resource(#[from] ResourceError),
}

impl Plugin for ToolShellPlugin {
    type Config = ToolShellConfig;
    type Input = Self::Config;
    type PrepareError = ToolRuntimeError;
    type ApplyError = ToolShellPluginError;

    fn name(&self) -> &str {
        "codeagent.tool.shell.suite"
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        if config.shells.is_empty() {
            return Err(ToolRuntimeError::InvalidDefinition {
                detail: "the shell suite needs at least one shell".into(),
            });
        }
        for shell in &config.shells {
            shell.options.validate(shell.kind)?;
        }
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .require::<ToolRuntimeService>()
            .require::<ShellExecutorService>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let runtime = context.service_snapshot::<ToolRuntimeService>()?;
        let shell = context.service_snapshot::<ShellExecutorService>()?;
        for tool in &config.shells {
            let rewriter = match tool.kind {
                ShellKind::Bash => crate::bash_rewriter(tool.jobs.is_some()),
                ShellKind::PowerShell => crate::powershell_rewriter(tool.jobs.is_some()),
            };
            let receipt = install_rewriter(&context, &config.scope, rewriter).await?;
            let build = match tool.kind {
                ShellKind::Bash => bash::definition,
                ShellKind::PowerShell => powershell::definition,
            };
            let definition = build(
                Arc::new(tool.options.clone()),
                shell.clone(),
                tool.jobs.clone(),
                context.cancellation(),
                tool.required_capabilities.clone(),
                receipt,
            )?
            .with_required_before(tool.required_before.clone());
            let registration =
                runtime.register(&config.scope, definition, tool.registration.clone())?;
            let owned = Registration {
                runtime: runtime.clone(),
                handle: Some(registration),
            };
            let label = format!("{:?}-registration", tool.kind);
            context
                .defer(label, move || async move { owned.unregister() })
                .map_err(ResourceError::from)?;
        }
        Ok(())
    }
}

struct Registration {
    runtime: Arc<ToolRuntimeService>,
    handle: Option<tool_execution_contracts::ToolRegistration>,
}

impl Registration {
    fn unregister(mut self) -> Result<(), ToolRuntimeError> {
        match self.handle.take() {
            Some(handle) => match self.runtime.unregister(&handle) {
                Ok(_) | Err(ToolRuntimeError::Unavailable) => Ok(()),
                Err(error) => Err(error),
            },
            None => Ok(()),
        }
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            let _ = self.runtime.unregister(&handle);
        }
    }
}

async fn install_rewriter(
    context: &PluginRunContext,
    scope: &ScopeKey,
    rewriter: ToolInputRewriter,
) -> Result<tool_execution_contracts::ToolInputRewriteRegistration, ToolShellPluginError> {
    Ok(ToolInputRewriterPlugin::install_owned(
        context.clone(),
        &ToolInputRewriterConfig {
            scope: scope.clone(),
            priority: 0,
            rewriter,
        },
    )
    .await?)
}
