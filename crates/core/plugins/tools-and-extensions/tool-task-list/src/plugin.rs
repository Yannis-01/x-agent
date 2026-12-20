//! Cordis adapter for the task list tools. The composition root supplies the
//! task directory and the scope; the adapter owns the store, publishes the
//! task list service, registers the five definitions and emits
//! `todo.updated` through the host event bus.

mod event_envelope;
mod factory;
mod hooks;
mod public_events;

use std::{path::PathBuf, sync::Arc};

use codeagent_plugin_tool_runtime::{ToolPresentation, ToolSessionDiscoveryService};
use cordis_plugin_sdk::{
    Context, DispatchMode, Event, EventRouting, InjectSpec, Plugin, PluginRunContext, ResourceError,
};
use core_runtime_services::public_events::PublicEventMappingService;
use hook_management_contracts::services::CodeAgentHooksService;
use task_list_contracts::{TaskList, TaskTrack, TaskTrackSelector, TaskTrackSelectorService};
use tool_execution_contracts::{
    ScopeKey, ToolCatalog, ToolRegistrationOptions, ToolRuntimeError, ToolRuntimeService,
};

pub use factory::Factory;
pub use hooks::CordisTaskHooks;

use crate::{
    FileTaskList, TaskListEvent, TaskTools, TodoEvents, TodoStore, TodoUpdated,
    TodoUpdatedProperties,
};

/// Environment variable that selects the track the model sees.
///
/// `1` shows the Task suite and `0` shows `TodoWrite`. Any other value, and an
/// unset variable, keep the Task suite. It is read once, when the plugin
/// mounts.
pub const ENABLE_TASKS_ENV: &str = "CODEAGENT3_ENABLE_TASKS";

/// Reads one environment variable, mirroring `std::env::var`.
///
/// Production assembly reads through the environment service. Tests supply
/// their own reader so that one test never changes what another test reads.
pub type ReadEnv = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// The track the model sees.
///
/// A selector published by another plugin decides first. It is asked once,
/// when the plugin mounts, and `None` means it does not decide. Otherwise
/// `CODEAGENT3_ENABLE_TASKS` decides.
fn selected_track(selector: Option<&TaskTrackSelectorService>, read_env: &ReadEnv) -> TaskTrack {
    if let Some(track) = selector.and_then(|selector| selector.select()) {
        return track;
    }
    match tasks_enabled_from_env(read_env) {
        Some(true) => TaskTrack::Tasks,
        Some(false) => TaskTrack::TodoWrite,
        None => TaskTrack::Tasks,
    }
}

/// `CODEAGENT3_ENABLE_TASKS`: `1` and `0` are the only values that decide.
fn tasks_enabled_from_env(read_env: &ReadEnv) -> Option<bool> {
    let value = read_env(ENABLE_TASKS_ENV)?;
    match value.trim() {
        "1" => Some(true),
        "0" => Some(false),
        _ => None,
    }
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
    /// Reader of `CODEAGENT3_ENABLE_TASKS`. `None` reads through the
    /// environment service.
    pub read_env: Option<ReadEnv>,
    /// Registration options of each of the five definitions.
    pub registrations: Vec<ToolRegistrationOptions>,
}

fn process_read_env() -> ReadEnv {
    Arc::new(|name| crate::env_access::ENVIRONMENT.var(name).ok())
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
            .require::<ToolSessionDiscoveryService>()
            .optional::<CodeAgentHooksService>()
            .optional::<task_list_contracts::TaskHooksService>()
            .optional::<TaskTrackSelectorService>()
            .optional::<PublicEventMappingService>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let runtime = context.service_snapshot::<ToolRuntimeService>()?;
        let discovery = context.service_snapshot::<ToolSessionDiscoveryService>()?;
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
        let track = selected_track(
            context
                .service_snapshot::<TaskTrackSelectorService>()
                .ok()
                .as_deref(),
            &config.read_env.clone().unwrap_or_else(process_read_env),
        );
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
            options.enabled = (track == TaskTrack::Tasks) != todo;
            // 四个 `Task*` 工具常驻；`TodoWrite` 可延迟，开启延迟加载后模型先经
            // `ToolSearch` 发现它再调用。
            let receipt = if todo {
                discovery.register(
                    &config.scope,
                    definition,
                    options,
                    ToolPresentation {
                        search_hint: Some("todo list track progress".to_owned()),
                        defer_loading: true,
                    },
                )?
            } else {
                runtime.register(&config.scope, definition, options)?
            };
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
