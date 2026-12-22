//! Cordis adapter entry for the `tool_task` L2 plugin.

mod factory;

pub use factory::{Activation, Factory};

use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Service};
use std::sync::Arc;
use task_jobs_contracts::TaskJobs;
use tool_execution_contracts::{
    ScopeKey, ToolCatalog, ToolRegistrationOptions, ToolRuntimeService,
};

use crate::tools::TaskTools;
use crate::tools::TASK_OUTPUT_TOOL_NAME;

/// The assembled task tools. Both definitions share one port to the registry.
#[derive(Clone)]
pub struct TaskToolService(Arc<TaskTools>);

impl Service for TaskToolService {
    const NAME: &'static str = "codeagent.tool.task";
}

impl TaskToolService {
    /// Wraps a registry port into the published service.
    pub fn new(jobs: Arc<dyn TaskJobs>) -> Self {
        Self(Arc::new(TaskTools::new(jobs)))
    }

    /// The shared tool set behind this service.
    pub fn tools(&self) -> &Arc<TaskTools> {
        &self.0
    }

    /// Registers both definitions on the tool runtime; retirement unregisters them.
    ///
    /// `scope` is the authority scope minted by the assembler. Without it nothing
    /// is registered: the runtime rejects ownerless registrations.
    pub fn register(
        &self,
        context: &PluginRunContext,
        runtime: &Arc<ToolRuntimeService>,
        scope: &ScopeKey,
    ) -> Result<(), tool_execution_contracts::ToolRuntimeError> {
        let options = ToolRegistrationOptions::new(
            tool_execution_contracts::ToolRegistrationOwner::new(),
            tool_execution_contracts::ToolSourceId::new(crate::PLUGIN_ID)?,
        );
        let output = runtime.register(scope, self.0.output_definition()?, options.clone())?;
        let stop = runtime.register(scope, self.0.stop_definition()?, options)?;
        // TaskOutput 只读取任务状态：向权限插件登记豁免。TaskStop 会终止任务，照常进入
        // 权限判断。登记表缺席时两者都照常判断。
        let source = tool_execution_contracts::ToolSourceId::new(crate::PLUGIN_ID)?;
        let output_name = tool_execution_contracts::ToolName::new(TASK_OUTPUT_TOOL_NAME)?;
        let exempt = context
            .service_snapshot::<permission_contracts::PermissionExemptToolsService>()
            .ok()
            .map(|registry| {
                permission_contracts::ManagePermissionExemptTools::register(
                    registry.as_ref(),
                    source.clone(),
                    Some(vec![output_name.clone()]),
                )
            });
        let exempt_registry =
            context.service_snapshot::<permission_contracts::PermissionExemptToolsService>().ok();
        let runtime = runtime.clone();
        context
            .defer("task-tools", move || async move {
                if let (Some(registry), Some(receipt)) = (exempt_registry, exempt) {
                    permission_contracts::ManagePermissionExemptTools::unregister(
                        registry.as_ref(),
                        &receipt,
                    );
                }
                use tool_execution_contracts::ToolCatalog;
                runtime.unregister(&output)?;
                runtime.unregister(&stop)?;
                Ok::<(), tool_execution_contracts::ToolRuntimeError>(())
            })
            .map_err(|_| tool_execution_contracts::ToolRuntimeError::Unavailable)?;
        Ok(())
    }
}

/// Host configuration for the task tools: the registry port and the authority scope.
pub struct TaskToolConfig {
    /// The port to the task registry. The plugin depends on the contract, not
    /// on a concrete registry crate.
    pub jobs: Arc<dyn TaskJobs>,
    /// The tool runtime authority scope; `None` publishes only the service.
    pub tool_scope: Option<ScopeKey>,
}

/// Publishes the task tool service and registers the tools on the runtime.
pub struct TaskToolPlugin;

impl Plugin for TaskToolPlugin {
    type Config = TaskToolConfig;
    type Input = TaskToolConfig;
    type PrepareError = std::io::Error;
    type ApplyError = std::io::Error;

    fn name(&self) -> &str {
        TaskToolService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        // The tool runtime is optional: without it the plugin only publishes its service.
        InjectSpec::none()
            .optional::<ToolRuntimeService>()
            .optional::<permission_contracts::PermissionExemptToolsService>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let service = Arc::new(TaskToolService::new(config.jobs.clone()));
        context
            .provide(service.clone())
            .map_err(std::io::Error::other)?;
        if let (Ok(runtime), Some(scope)) = (
            context.service_snapshot::<ToolRuntimeService>(),
            config.tool_scope.clone(),
        ) {
            service
                .register(&context, &runtime, &scope)
                .map_err(std::io::Error::other)?;
        }
        Ok(())
    }
}
