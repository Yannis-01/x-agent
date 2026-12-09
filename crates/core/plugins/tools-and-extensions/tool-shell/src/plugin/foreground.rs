//! Foreground tool registration over the shared Runtime and Shell ports.
//!
//! The composition root installs the matching rewrite producer (see
//! [`bash_rewriter`] or [`powershell_rewriter`]) and passes its exact receipt
//! into the plugin configuration; the adapter only registers the definition.
//! Before policies are supplied by the host through exact policy identities.

use crate::{ShellForegroundOptions, bash, powershell};
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, ResourceError};
use shell_contracts::{ShellExecutorService, ShellKind};
use std::sync::Arc;
use tool_execution_contracts::{
    ScopeKey, ToolCapability, ToolCatalog, ToolInputRewriteInput, ToolInputRewriteRegistration,
    ToolInputRewriter, ToolPolicyId, ToolRegistration, ToolRegistrationOptions, ToolRuntimeError,
    ToolRuntimeService,
};

/// Trusted assembly of one foreground shell tool.
#[derive(Clone)]
pub struct ShellForegroundConfig {
    /// Host selection, never a model argument or inferred Runtime role.
    pub kind: ShellKind,
    pub scope: ScopeKey,
    pub registration: ToolRegistrationOptions,
    pub required_capabilities: Vec<ToolCapability>,
    pub options: ShellForegroundOptions,
    /// The task registry used for `run_in_background`; `None` rejects that flag.
    pub jobs: Option<Arc<dyn task_jobs_contracts::TaskJobs>>,
    /// The composition root installs the matching rewrite producer on the
    /// shared Runtime and passes its exact receipt here.
    pub required_rewrite: ToolInputRewriteRegistration,
    /// Before policies are owned by the host; every listed identity must be
    /// present and evaluated before dispatch.
    pub required_before: Vec<ToolPolicyId>,
}

/// Frozen effective Bash value for one bound definition. The composition root
/// installs this through the shared Runtime's input rewriter.
pub fn bash_rewriter(background_available: bool) -> ToolInputRewriter {
    rewriter(ShellKind::Bash, background_available)
}

/// Frozen effective PowerShell value for one bound definition.
pub fn powershell_rewriter(background_available: bool) -> ToolInputRewriter {
    rewriter(ShellKind::PowerShell, background_available)
}

fn rewriter(kind: ShellKind, background_available: bool) -> ToolInputRewriter {
    Arc::new(move |input: Arc<ToolInputRewriteInput>| {
        Box::pin(async move {
            if input.is_required() {
                prepare(kind, background_available, input.arguments().clone())
            } else {
                Ok(input.arguments().clone())
            }
        })
    })
}

fn prepare(
    kind: ShellKind,
    background_available: bool,
    value: serde_json::Value,
) -> Result<serde_json::Value, ToolRuntimeError> {
    match kind {
        ShellKind::Bash => bash::prepare(background_available, value),
        ShellKind::PowerShell => powershell::prepare(background_available, value),
    }
}

pub struct ShellForegroundPlugin;

#[derive(Debug, thiserror::Error)]
pub enum ShellForegroundPluginError {
    #[error(transparent)]
    Dependency(#[from] cordis_plugin_sdk::ServiceLookupError),
    #[error(transparent)]
    Runtime(#[from] ToolRuntimeError),
    #[error(transparent)]
    Resource(#[from] ResourceError),
}

struct Registration {
    runtime: Arc<ToolRuntimeService>,
    handle: Option<ToolRegistration>,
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

impl Plugin for ShellForegroundPlugin {
    type Config = ShellForegroundConfig;
    type Input = Self::Config;
    type PrepareError = ToolRuntimeError;
    type ApplyError = ShellForegroundPluginError;

    fn name(&self) -> &str {
        "codeagent.tool.shell.foreground"
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        config.options.validate(config.kind)?;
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
        let build = match config.kind {
            ShellKind::Bash => bash::definition,
            ShellKind::PowerShell => powershell::definition,
        };
        let definition = build(
            Arc::new(config.options.clone()),
            shell,
            config.jobs.clone(),
            context.cancellation(),
            config.required_capabilities.clone(),
            config.required_rewrite.clone(),
        )?;
        let definition = definition.with_required_before(config.required_before.clone());
        let receipt = runtime.register(&config.scope, definition, config.registration.clone())?;
        let owned = Registration {
            runtime,
            handle: Some(receipt),
        };
        context
            .defer("shell-foreground-registration", move || async move {
                owned.unregister()
            })
            .map_err(ResourceError::from)?;
        Ok(())
    }
}
