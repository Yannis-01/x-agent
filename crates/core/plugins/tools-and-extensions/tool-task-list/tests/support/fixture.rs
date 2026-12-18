//! Test support: a real tool runtime with the task list plugin mounted, and a
//! way to issue calls as a session.
#![allow(dead_code)]

use codeagent_plugin_tool_runtime::{ToolRuntimeHost, ToolRuntimeLimits};
use cordis_plugin_sdk::{
    Context, InjectSpec, Plugin, PluginRunContext, PreparedPlugin, Runtime, Service,
    ServiceVisibility, sdk::PropertyContextExt,
};
use cordis_plugin_sdk::{Listener, sdk::FunctionPlugin};
use core_contracts::{AgentId, CallContext, SessionId, ToolCallId};
use hook_management_contracts::{
    CodeAgentHooks, ExecuteCodeAgentHookRequest, HookBatchResult, HookDisposer, HookError,
    HookFuture, HookInfo, HookRegistration, HookScope, HookSelector,
    services::CodeAgentHooksService,
};
use std::{
    collections::BTreeSet,
    num::NonZeroUsize,
    sync::{Arc, Mutex},
    time::Duration,
};
use tool_execution_contracts::*;

/// Limits sized for a single-tool test runtime.
pub fn limits() -> ToolRuntimeLimits {
    let n = |v| NonZeroUsize::new(v).unwrap();
    ToolRuntimeLimits {
        max_json_depth: n(32),
        cancellation_poll: Duration::from_millis(2),
        progress_interval: Duration::from_millis(20),
        governance_timeout: Some(Duration::from_secs(2)),
    }
}

/// One real bounded recorder shared by the tests in this crate.
pub fn recorder() -> observability_service_contracts::OperationRecorder {
    use codeagent_plugin_observability_service::{OperationRecordLimits, OperationRecordsHost};
    use std::sync::OnceLock;
    static HOST: OnceLock<OperationRecordsHost> = OnceLock::new();
    HOST.get_or_init(|| {
        let n = |v| NonZeroUsize::new(v).unwrap();
        OperationRecordsHost::new(OperationRecordLimits {
            max_operations: n(256),
            max_active: n(128),
            max_marks: n(32),
            max_query: n(256),
            max_storage_bytes: n(4 * 1024 * 1024),
        })
        .unwrap()
    })
    .recorder()
}

/// A mounted task list plugin with its runtime.
pub struct Mounted {
    pub runtime: Runtime,
    pub service: Arc<ToolRuntimeService>,
    pub authority: Arc<ToolAuthority>,
    pub tasks: Arc<task_list_contracts::TaskListService>,
    /// The plugin's fiber; disposing it withdraws the whole assembly.
    pub plugin: cordis_plugin_sdk::FiberHandle,
}

/// A hook pipeline that blocks exactly one event.
struct BlockingHooks(&'static str);

impl CodeAgentHooks for BlockingHooks {
    fn execute<'a>(
        &'a self,
        request: ExecuteCodeAgentHookRequest,
    ) -> HookFuture<'a, HookBatchResult> {
        let blocked = request.hook_name == self.0;
        Box::pin(async move {
            Ok(HookBatchResult {
                additional_contexts: Vec::new(),
                blocking_errors: if blocked {
                    vec!["verification refused".to_owned()]
                } else {
                    Vec::new()
                },
                outcome: if blocked {
                    hook_management_contracts::HookOutcome::Blocked
                } else {
                    hook_management_contracts::HookOutcome::Success
                },
                provenance: Vec::new(),
                generation: 0,
                decision: None,
                updated_input: None,
                updated_tool_output: None,
                updated_mcp_tool_output: None,
                stop_loop: false,
                results: Vec::new(),
                diagnostics: Vec::new(),
            })
        })
    }

    fn register(&self, _: HookScope, _: Vec<HookRegistration>) -> Result<HookDisposer, HookError> {
        Err(HookError::Unavailable("not used by the task tools".into()))
    }

    fn unregister(&self, _: HookScope, _: HookSelector) -> Result<(), HookError> {
        Ok(())
    }

    fn replace_scope(&self, _: HookScope, _: Vec<HookRegistration>) -> Result<u64, HookError> {
        Ok(0)
    }

    fn replace(&self, _: Vec<HookRegistration>) -> Result<u64, HookError> {
        Ok(0)
    }

    fn event_catalog(&self) -> Vec<hook_management_contracts::HookEventMetadata> {
        Vec::new()
    }

    fn hooks_disabled(&self, _: &std::path::Path, _: &str) -> Result<bool, HookError> {
        Ok(false)
    }

    fn list(&self, _: &std::path::Path, _: &str) -> Result<Vec<HookInfo>, HookError> {
        Ok(Vec::new())
    }

    fn prepare_settings<'a>(&'a self, _: &'a std::path::Path, _: &'a str) -> HookFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }

    fn set_disabled(&self, _: bool) -> Result<(), HookError> {
        Ok(())
    }

    fn end_session(&self, _: &str) -> Result<(), HookError> {
        Ok(())
    }
}

/// Publishes the blocking hook pipeline as a host service.
struct BlockingHooksPlugin;

impl Plugin for BlockingHooksPlugin {
    type Config = Arc<CodeAgentHooksService>;
    type Input = Self::Config;
    type PrepareError = std::convert::Infallible;
    type ApplyError = cordis_plugin_sdk::ResourceError;

    fn name(&self) -> &str {
        "test.blocking-task-hooks"
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        context.provide(config.clone())?;
        Ok(())
    }
}

/// A selector published by a controlling plugin; `None` means it abstains.
#[derive(Clone, Copy)]
struct FixedTrack(Option<task_list_contracts::TaskTrack>);

impl task_list_contracts::TaskTrackSelector for FixedTrack {
    fn select(&self) -> Option<task_list_contracts::TaskTrack> {
        self.0
    }
}

/// Publishes the selector service with the configured choice.
async fn publish_track(
    context: &Context,
    track: Option<task_list_contracts::TaskTrack>,
) -> Result<(), Box<dyn std::error::Error>> {
    context
        .spawn(PreparedPlugin::prepare(TrackPlugin, FixedTrack(track))?)
        .await?;
    Ok(())
}

/// Hosts a `TaskTrackSelectorService` over a fixed selector.
struct TrackPlugin;

impl Plugin for TrackPlugin {
    type Config = FixedTrack;
    type Input = Self::Config;
    type PrepareError = std::convert::Infallible;
    type ApplyError = cordis_plugin_sdk::ResourceError;

    fn name(&self) -> &str {
        "test.task-track"
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let selector: Arc<dyn task_list_contracts::TaskTrackSelector> = Arc::new(*config);
        context.provide(Arc::new(
            task_list_contracts::TaskTrackSelectorService::new(selector),
        ))?;
        Ok(())
    }
}

/// Mounts a runtime and the task list plugin rooted at `task_root`.
pub async fn mount(task_root: &std::path::Path) -> Result<Mounted, Box<dyn std::error::Error>> {
    mount_with(task_root, None, None).await
}

/// Mounts with a controlling plugin that selects the Task track or `TodoWrite`.
pub async fn mount_with_track(
    task_root: &std::path::Path,
    enabled: bool,
) -> Result<Mounted, Box<dyn std::error::Error>> {
    mount_with(
        task_root,
        Some(if enabled {
            Some(task_list_contracts::TaskTrack::Tasks)
        } else {
            Some(task_list_contracts::TaskTrack::TodoWrite)
        }),
        None,
    )
    .await
}

/// Mounts with the Task track selected and a hook pipeline that blocks
/// `blocked_event`.
pub async fn mount_with_blocking_hook(
    task_root: &std::path::Path,
    blocked_event: &'static str,
) -> Result<Mounted, Box<dyn std::error::Error>> {
    mount_with(task_root, None, Some(blocked_event)).await
}

/// Mounts with `CODEAGENT3_ENABLE_TASKS` reading back as `value`.
pub async fn mount_with_env(
    task_root: &std::path::Path,
    value: Option<&str>,
) -> Result<Mounted, Box<dyn std::error::Error>> {
    mount_with_options(task_root, None, None, value).await
}

/// Mounts with a selector choice, when given, and, when given, a hook pipeline
/// that blocks that one event. The inner `None` is a selector that abstains.
pub async fn mount_with(
    task_root: &std::path::Path,
    track: Option<Option<task_list_contracts::TaskTrack>>,
    blocked_event: Option<&'static str>,
) -> Result<Mounted, Box<dyn std::error::Error>> {
    mount_with_options(task_root, track, blocked_event, None).await
}

async fn mount_with_options(
    task_root: &std::path::Path,
    track: Option<Option<task_list_contracts::TaskTrack>>,
    blocked_event: Option<&'static str>,
    tasks_env: Option<&str>,
) -> Result<Mounted, Box<dyn std::error::Error>> {
    let authority = Arc::new(ToolAuthority::new());
    let host = Arc::new(
        ToolRuntimeHost::new(
            Arc::clone(&authority),
            limits(),
            tokio::runtime::Handle::current(),
            recorder(),
        )
        .unwrap(),
    );
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    if let Some(track) = track {
        publish_track(&root, track).await?;
    }
    if let Some(event) = blocked_event {
        let hooks = Arc::new(CodeAgentHooksService(Arc::new(BlockingHooks(event))));
        root.spawn(PreparedPlugin::prepare(BlockingHooksPlugin, hooks)?)
            .await?;
    }
    root.spawn(PreparedPlugin::prepare(
        codeagent_plugin_tool_runtime::ToolRuntimeProviderPlugin,
        host,
    )?)
    .await?;
    let service = root
        .reflect()
        .get::<ToolRuntimeService>(ServiceVisibility::Published)
        .ok()
        .flatten()
        .expect("tool runtime service");
    let scope = authority.root_scope();
    let plugin = root
        .spawn(PreparedPlugin::prepare(
            codeagent_plugin_tool_task_list::TaskListPlugin,
            codeagent_plugin_tool_task_list::TaskListConfig {
                task_root: task_root.to_path_buf(),
                scope,
                read_env: tasks_env.map(|value| {
                    let value = value.to_owned();
                    Arc::new(move |_: &str| Some(value.clone()))
                        as codeagent_plugin_tool_task_list::ReadEnv
                }),
                registrations: (0..5)
                    .map(|_| registration("codeagent/tool/task-list"))
                    .collect(),
            },
        )?)
        .await?;
    let tasks = root
        .reflect()
        .get::<task_list_contracts::TaskListService>(ServiceVisibility::Published)
        .ok()
        .flatten()
        .expect("task list service");
    Ok(Mounted {
        runtime,
        service,
        authority,
        tasks,
        plugin,
    })
}

fn registration(source: &str) -> ToolRegistrationOptions {
    ToolRegistrationOptions::new(
        ToolRegistrationOwner::new(),
        ToolSourceId::new(source).expect("valid tool source"),
    )
}

impl Mounted {
    /// Records every `todo.updated` event until the returned handle is dropped.
    pub async fn record_todo_updates(
        &self,
    ) -> (
        Arc<Mutex<Vec<codeagent_plugin_tool_task_list::TodoUpdatedProperties>>>,
        cordis_plugin_sdk::FiberHandle,
    ) {
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&events);
        let handle = self
            .runtime
            .context()
            .plugin(
                FunctionPlugin::new(
                    "test.todo-updates",
                    move |run: PluginRunContext, _: Arc<()>| {
                        let sink = Arc::clone(&sink);
                        let registered = run
                            .on(
                                Listener::<codeagent_plugin_tool_task_list::TodoUpdated>::sync(
                                    move |_, payload| {
                                        sink.lock().unwrap().push(payload.properties.clone());
                                        Ok(())
                                    },
                                ),
                            )
                            .map(|_| ());
                        async move { registered }
                    },
                ),
                (),
            )
            .await
            .expect("subscribe to todo updates");
        (events, handle)
    }

    /// A call context for `session`, issued by `agent`.
    pub fn context(&self, session: &str, agent: &str) -> ToolCallContext {
        let caller = self
            .authority
            .caller(
                AgentId::from(agent.to_owned()),
                SessionId::from(session.to_owned()),
                Vec::new(),
            )
            .unwrap();
        let access =
            ToolAccessPolicy::new(caller, self.authority.root_scope(), None, BTreeSet::new())
                .unwrap();
        let mut request = CallContext::new(
            "request".into(),
            "trace".into(),
            std::time::Instant::now() + Duration::from_secs(10),
            "subject".into(),
        );
        request.session_id = Some(SessionId::from(session.to_owned()));
        ToolCallContext::new(request, access).unwrap()
    }

    /// Invokes `tool` with `arguments` and returns the completed result.
    pub async fn call(
        &self,
        tool: &str,
        arguments: serde_json::Value,
        session: &str,
        agent: &str,
    ) -> Result<ToolResult, ToolRuntimeError> {
        let call = ToolCall {
            call_id: ToolCallId::from(format!("call-{}", tool)),
            name: ToolName::new(tool).unwrap(),
            arguments,
        };
        let result = match self
            .service
            .prepare(call, self.context(session, agent))
            .await?
        {
            ToolPreparation::Ready(prepared) => self.service.invoke(prepared).await?,
            ToolPreparation::Finished(result) => result,
        };
        match result.outcome() {
            Ok(ToolOutcome::Completed(result)) => Ok(result.clone()),
            Ok(ToolOutcome::Deferred { reason }) => Ok(ToolResult {
                content: reason.clone(),
                structured: None,
                truncated: false,
                is_error: false,
            }),
            Ok(ToolOutcome::Denied { reason, .. }) => Err(ToolRuntimeError::Execution {
                detail: reason.clone(),
            }),
            Err(error) => Err(error.clone()),
        }
    }
}

/// Resolves a published service from a Cordis context.
pub fn lookup_service<S: Service>(
    context: &Context,
) -> Result<Arc<S>, cordis_plugin_sdk::ServiceLookupError> {
    let service = context.get::<S>()?;
    Ok(Arc::clone(service.trace(context.clone()).original()))
}
