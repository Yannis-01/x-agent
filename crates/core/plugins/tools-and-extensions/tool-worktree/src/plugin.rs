//! Cordis adapter entry for the `tool_worktree` L2 plugin.

mod factory;

pub use factory::{Activation, Factory};

use crate::tools::WorktreeTools;
use context_management_contracts::session::service::SessionWorktreeService;
use cordis_plugin_sdk::{
    InjectSpec, Plugin, PluginRunContext, Service, ServiceLookupError, ServiceRef,
};
use std::{io, sync::Arc};
use tool_execution_contracts::{
    ScopeKey, ToolCatalog, ToolRegistrationOptions, ToolRegistrationOwner, ToolRuntimeError,
    ToolRuntimeService,
};

/// Published marker/facade service confirming `tool_worktree` readiness.
#[derive(Clone)]
pub struct WorktreeToolService(Arc<WorktreeTools>);

impl Service for WorktreeToolService {
    const NAME: &'static str = "codeagent.tool.worktree";
}

impl WorktreeToolService {
    pub fn new(session_worktree: ServiceRef<SessionWorktreeService>) -> Self {
        Self(Arc::new(WorktreeTools::new(session_worktree)))
    }

    pub fn registered_tools(&self) -> &[&'static str] {
        &[
            crate::ENTER_WORKTREE_TOOL_NAME,
            crate::EXIT_WORKTREE_TOOL_NAME,
        ]
    }

    pub fn tools(&self) -> &Arc<WorktreeTools> {
        &self.0
    }

    pub fn register(
        &self,
        context: &PluginRunContext,
        runtime: &Arc<ToolRuntimeService>,
        scope: &ScopeKey,
    ) -> Result<(), ToolRuntimeError> {
        let options = ToolRegistrationOptions::new(
            ToolRegistrationOwner::new(),
            tool_execution_contracts::ToolSourceId::new(crate::PLUGIN_ID)?,
        );
        let enter = runtime.register(scope, self.0.enter_definition()?, options.clone())?;
        let exit = runtime.register(scope, self.0.exit_definition()?, options)?;
        let runtime = Arc::clone(runtime);
        context
            .defer("worktree-tools", move || async move {
                runtime.unregister(&enter)?;
                runtime.unregister(&exit)?;
                Ok::<(), ToolRuntimeError>(())
            })
            .map_err(|_| ToolRuntimeError::Unavailable)?;
        Ok(())
    }
}

#[derive(Default)]
pub struct WorktreeToolConfig {
    pub tool_scope: Option<ScopeKey>,
}

pub struct WorktreeToolPlugin;

#[derive(Debug, thiserror::Error)]
pub enum WorktreeToolPluginError {
    #[error("missing required dependency: {0}")]
    Lookup(#[from] ServiceLookupError),
    #[error("tool runtime error: {0}")]
    ToolRuntime(#[from] ToolRuntimeError),
    #[error("io error: {0}")]
    Io(#[from] io::Error),
}

impl Plugin for WorktreeToolPlugin {
    type Config = WorktreeToolConfig;
    type Input = WorktreeToolConfig;
    type PrepareError = std::convert::Infallible;
    type ApplyError = WorktreeToolPluginError;

    fn name(&self) -> &str {
        WorktreeToolService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .require::<SessionWorktreeService>()
            .optional::<ToolRuntimeService>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let session_worktree = context.get::<SessionWorktreeService>()?;
        let service = Arc::new(WorktreeToolService::new(session_worktree));
        if let Some(scope) = config.tool_scope.as_ref()
            && let Ok(runtime_ref) = context.get::<ToolRuntimeService>()
        {
            let runtime = runtime_ref.call(|rt, _| Arc::new(rt.clone()))?;
            service.register(&context, &runtime, scope)?;
        }
        context
            .provide(service)
            .map_err(|err| WorktreeToolPluginError::Io(io::Error::other(err)))?;
        Ok(())
    }
}
