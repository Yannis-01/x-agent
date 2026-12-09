//! Cordis adapter for the task list tools. The composition root supplies the
//! task directory and the scope; the adapter owns the store, publishes the
//! task list service and registers the five definitions.

mod factory;
mod hooks;

use std::{path::PathBuf, sync::Arc};

use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, ResourceError};
use hook_management_contracts::services::CodeAgentHooksService;
use task_list_contracts::TaskList;
use tool_execution_contracts::{
    ScopeKey, ToolCatalog, ToolRegistrationOptions, ToolRuntimeError, ToolRuntimeService,
};

pub use factory::Factory;
pub use hooks::CordisTaskHooks;

use crate::{FileTaskList, TaskTools, TodoStore};

/// Trusted assembly of the task list tools.
#[derive(Clone)]
pub struct TaskListConfig {
    /// Root directory holding one subdirectory per session.
    pub task_root: PathBuf,
    /// Authorization scope of the tool runtime.
    pub scope: ScopeKey,
    /// Registration options of each of the five definitions.
    pub registrations: Vec<ToolRegistrationOptions>,
    /// Whether the Task suite is the visible track; `TodoWrite` takes the
    /// inverse. Both tracks stay registered either way.
    pub task_track_enabled: bool,
}

/// Publishes the task list and registers `TodoWrite` plus the Task suite.
pub struct TaskListPlugin;

#[derive(Debug, thiserror::Error)]
pub enum TaskListPluginError {
    #[error(transparent)]
    Dependency(#[from] cordis_plugin_sdk::ServiceLookupError),
    #[error(transparent)]
    Runtime(#[from] ToolRuntimeError),
    #[error(transparent)]
    Resource(#[from] ResourceError),
}

impl Plugin for TaskListPlugin {
    type Config = TaskListConfig;
    type Input = Self::Config;
    type PrepareError = ToolRuntimeError;
    type ApplyError = TaskListPluginError;

    fn name(&self) -> &str {
        "codeagent.tools.task-list"
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        if config.registrations.len() != 5 {
            return Err(ToolRuntimeError::InvalidDefinition {
                detail: "the task list suite needs one registration per definition".into(),
            });
        }
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .require::<ToolRuntimeService>()
            .optional::<CodeAgentHooksService>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let runtime = context.service_snapshot::<ToolRuntimeService>()?;
        let tasks: Arc<dyn TaskList> = Arc::new(FileTaskList::new(config.task_root.clone()));
        context
            .provide(Arc::new(task_list_contracts::TaskListService::new(
                tasks.clone(),
            )))
            .map_err(|error| TaskListPluginError::Resource(error.into()))?;
        let hooks: Arc<dyn crate::tools::TaskHooks> =
            if let Ok(hooks) = context.service_snapshot::<CodeAgentHooksService>() {
                Arc::new(CordisTaskHooks::new(hooks))
            } else {
                Arc::new(crate::tools::NoTaskHooks)
            };
        let tools = Arc::new(TaskTools::new(tasks, Arc::new(TodoStore::new()), hooks));
        for (definition, mut options) in tools
            .definitions()?
            .into_iter()
            .zip(config.registrations.iter().cloned())
        {
            let label = format!("task-list-{}", definition.name.as_str());
            // The two tracks are mutually exclusive: the switch decides which
            // definitions the model sees. Both stay registered either way, so
            // a caller that already holds a reference keeps a valid binding.
            let todo = definition.name.as_str() == crate::TODO_WRITE_TOOL_NAME;
            options.enabled = config.task_track_enabled != todo;
            let receipt = runtime.register(&config.scope, definition, options)?;
            let runtime = runtime.clone();
            context
                .defer(label, move || async move {
                    match runtime.unregister(&receipt) {
                        Ok(_) | Err(ToolRuntimeError::Unavailable) => {}
                        Err(error) => return Err(error),
                    }
                    Ok::<_, ToolRuntimeError>(())
                })
                .map_err(|error| TaskListPluginError::Resource(error.into()))?;
        }
        Ok(())
    }
}
