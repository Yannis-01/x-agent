//! Cordis adapter for the task list tools. The composition root supplies the
//! task directory and the scope; the adapter owns the store, publishes the
//! task list service, registers the five definitions and emits
//! `todo.updated` through the host event bus.

mod event_envelope;
mod factory;
mod hooks;
mod public_events;

use std::{path::PathBuf, sync::Arc};

use configuration_and_feature_flags_contracts::FeatureFlagSdk;
use cordis_plugin_sdk::{
    Context, DispatchMode, Event, EventRouting, InjectSpec, Plugin, PluginRunContext, ResourceError,
};
use core_runtime_services::public_events::PublicEventMappingService;
use hook_management_contracts::services::CodeAgentHooksService;
use task_list_contracts::TaskList;
use tool_execution_contracts::{
    ScopeKey, ToolCatalog, ToolRegistrationOptions, ToolRuntimeError, ToolRuntimeService,
};

pub use factory::Factory;
pub use hooks::CordisTaskHooks;

use crate::{
    FileTaskList, TaskListEvent, TaskTools, TodoEvents, TodoStore, TodoUpdated,
    TodoUpdatedProperties,
};

/// Feature flag that selects the track the model sees. The Task suite is the
/// default; `TodoWrite` is selected by setting the flag to `false`.
pub const TASK_TRACK_FEATURE: &str = "tasks.enabled";

/// Whether the Task suite is the visible track.
///
/// The flag is read once, when the plugin mounts. Only an explicit `false`
/// selects `TodoWrite`: an unconfigured key and an absent flag service both
/// keep the Task suite, so a host without flag infrastructure keeps its
/// default track.
fn task_track_enabled(flags: Option<&FeatureFlagSdk>) -> bool {
    flags
        .map(|flags| flags.get_feature_value::<bool>(TASK_TRACK_FEATURE, true))
        .unwrap_or(true)
}

/// The `todo.updated` outlet that broadcasts through the host event bus.
struct CordisTodoEvents(Context);

impl TodoEvents for CordisTodoEvents {
    fn updated(&self, event: TodoUpdatedProperties) {
        let session_id = event.session_id.clone();
        let event = TodoUpdated::envelope(
            event_envelope::now_event_id(),
            event_envelope::now_rfc3339(),
            &session_id,
            event,
        );
        emit::<TodoUpdated, _>(&self.0, event);
    }
}

/// Broadcasts one event; without a listener it does nothing.
fn emit<E: Event<Args = T, Output = ()>, T: Clone>(context: &Context, payload: T) {
    if let Ok(dispatch) =
        context.dispatch::<E>(EventRouting::Broadcast, payload, DispatchMode::Emit)
    {
        let _ = dispatch.emit_contained(|_| {});
    }
}

/// Trusted assembly of the task list tools.
#[derive(Clone)]
pub struct TaskListConfig {
    /// Root directory holding one subdirectory per session.
    pub task_root: PathBuf,
    /// Authorization scope of the tool runtime.
    pub scope: ScopeKey,
    /// Registration options of each of the five definitions.
    pub registrations: Vec<ToolRegistrationOptions>,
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
    #[error(transparent)]
    Io(#[from] std::io::Error),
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
            .optional::<task_list_contracts::TaskHooksService>()
            .optional::<FeatureFlagSdk>()
            .optional::<PublicEventMappingService>()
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
        // 传输适配器在场时登记待办事件的公开投影；适配器缺席不影响任务工具本身。
        if let Ok(registry) = context.service_snapshot::<PublicEventMappingService>() {
            public_events::register(&context, &registry)?;
        }
        let hooks: Arc<dyn crate::tools::TaskHooks> = if let Ok(published) =
            context.service_snapshot::<task_list_contracts::TaskHooksService>()
        {
            published
        } else if let Ok(hooks) = context.service_snapshot::<CodeAgentHooksService>() {
            Arc::new(CordisTaskHooks::new(hooks))
        } else {
            Arc::new(crate::tools::NoTaskHooks)
        };
        let events: Arc<dyn TodoEvents> = Arc::new(CordisTodoEvents(context.context().clone()));
        let tools = Arc::new(TaskTools::new(
            tasks,
            Arc::new(TodoStore::new()),
            hooks,
            events,
        ));
        let task_track_enabled =
            task_track_enabled(context.service_snapshot::<FeatureFlagSdk>().ok().as_deref());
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
            options.enabled = task_track_enabled != todo;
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
