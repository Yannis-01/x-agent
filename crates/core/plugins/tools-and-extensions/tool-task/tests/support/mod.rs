//! A real tool runtime plus the task tools, driven through the published service.

use codeagent_plugin_observability_service::{OperationRecordLimits, OperationRecordsHost};
use codeagent_plugin_tool_runtime::{
    ToolRuntimeHost, ToolRuntimeLimits, ToolRuntimeProviderPlugin,
};
use codeagent_plugin_tool_task::{TaskToolConfig, TaskToolPlugin};
use cordis_plugin_sdk::{PreparedPlugin, Runtime, Service, ServiceVisibility, sdk::PropertyContextExt};
use core_contracts::{AgentId, CallContext, SessionId, ToolCallId};
use serde_json::Value;
use std::{
    collections::BTreeSet,
    num::NonZeroUsize,
    sync::Arc,
    time::{Duration, Instant},
};
use task_jobs_contracts::TaskJobs;
use tool_execution_contracts::*;

/// One mounted stack: the tool runtime, the task tools and a registry port.
pub struct Mounted {
    pub authority: Arc<ToolAuthority>,
    pub service: Arc<ToolRuntimeService>,
    plugin: cordis_plugin_sdk::FiberHandle,
    registry: Option<RecordingRegistry>,
    _runtime: Runtime,
}

/// Records what the plugin registered with the permission exempt registry.
#[derive(Clone, Default)]
pub struct RecordingRegistry {
    /// Every call the plugin made, in order.
    pub calls: Arc<std::sync::Mutex<Vec<RecordedCall>>>,
}

/// One recorded registry interaction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecordedCall {
    /// A registration with the given source and tool names.
    Register { source: String, tools: Option<Vec<String>> },
    /// An unregistration.
    Unregister,
}

/// A `ManagePermissionExemptTools` that records calls instead of storing them.
pub struct Recorder(pub RecordingRegistry);

impl permission_contracts::ManagePermissionExemptTools for Recorder {
    fn register(
        &self,
        source: tool_execution_contracts::ToolSourceId,
        tools: Option<Vec<tool_execution_contracts::ToolName>>,
    ) -> permission_contracts::PermissionExemptRegistration {
        self.0.calls.lock().unwrap().push(RecordedCall::Register {
            source: source.as_str().to_owned(),
            tools: tools.map(|tools| {
                tools
                    .iter()
                    .map(|tool| tool.as_str().to_owned())
                    .collect()
            }),
        });
        permission_contracts::PermissionExemptRegistration::new()
    }
    fn unregister(
        &self,
        _registration: &permission_contracts::PermissionExemptRegistration,
    ) {
        self.0.calls.lock().unwrap().push(RecordedCall::Unregister);
    }
    fn is_exempt(
        &self,
        _source: &tool_execution_contracts::ToolSourceId,
        _name: &tool_execution_contracts::ToolName,
    ) -> bool {
        false
    }
}

/// A plugin that publishes a recording exempt registry.
pub struct ProvidesRegistry(pub RecordingRegistry);

impl cordis_plugin_sdk::Plugin for ProvidesRegistry {
    type Config = ();
    type Input = ();
    type PrepareError = std::io::Error;
    type ApplyError = std::io::Error;

    fn name(&self) -> &str {
        permission_contracts::PermissionExemptToolsService::NAME
    }

    fn prepare(&self, _config: ()) -> Result<Self::Input, Self::PrepareError> {
        Ok(())
    }

    fn inject(&self, _input: &Self::Input) -> cordis_plugin_sdk::InjectSpec {
        cordis_plugin_sdk::InjectSpec::none()
    }

    async fn apply(
        &self,
        context: cordis_plugin_sdk::PluginRunContext,
        _input: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let registry = self.0.clone();
        context
            .provide(Arc::new(
                permission_contracts::PermissionExemptToolsService::new(Arc::new(Recorder(registry))),
            ))
            .map(|_| ())
            .map_err(std::io::Error::other)
    }
}

fn limits() -> ToolRuntimeLimits {
    let n = |v| NonZeroUsize::new(v).unwrap();
    ToolRuntimeLimits {
        max_json_depth: n(32),
        cancellation_poll: Duration::from_millis(2),
        progress_interval: Duration::from_millis(20),
        governance_timeout: Some(Duration::from_secs(2)),
    }
}

fn recorder() -> observability_service_contracts::OperationRecorder {
    let n = |v| NonZeroUsize::new(v).unwrap();
    OperationRecordsHost::new(OperationRecordLimits {
        max_operations: n(256),
        max_active: n(128),
        max_marks: n(32),
        max_query: n(256),
        max_storage_bytes: n(4 * 1024 * 1024),
    })
    .unwrap()
    .recorder()
}

/// Mounts the tool runtime and the task tools; the registry is supplied by the test.
pub async fn mount(jobs: Arc<dyn TaskJobs>) -> Result<Mounted, Box<dyn std::error::Error>> {
    mount_with(jobs, None).await
}

/// Mounts the stack with an optional exempt registry; returns it alongside the stack.
pub async fn mount_with(
    jobs: Arc<dyn TaskJobs>,
    registry: Option<RecordingRegistry>,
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
    root.spawn(PreparedPlugin::prepare(ToolRuntimeProviderPlugin, host).unwrap())
        .await
        .unwrap();
    if let Some(registry) = &registry {
        root.spawn(PreparedPlugin::prepare(
            ProvidesRegistry(registry.clone()),
            (),
        )?)
        .await
        .unwrap();
    }
    let service = root
        .reflect()
        .get::<ToolRuntimeService>(ServiceVisibility::Published)
        .ok()
        .flatten()
        .unwrap();
    let fiber = root
        .spawn(PreparedPlugin::prepare(
            TaskToolPlugin,
            TaskToolConfig {
                jobs,
                tool_scope: Some(authority.root_scope()),
            },
        )?)
        .await
        .unwrap();
    assert!(
        !matches!(fiber.state().state, cordis_plugin_sdk::FiberState::Failed),
        "the task tools must mount: {:?}",
        fiber.state()
    );
    Ok(Mounted {
        authority,
        service,
        plugin: fiber,
        registry,
        _runtime: runtime,
    })
}

impl Mounted {
    /// Retires the task tool plugin; the runtime itself stays mounted.
    pub async fn retire(self) {
        self.plugin.dispose().await.unwrap();
    }

    /// A call from `session`, authenticated by the authority rather than by arguments.
    pub fn context(&self, session: &str) -> ToolCallContext {
        let caller = self
            .authority
            .caller(
                AgentId::from("agent".to_owned()),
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
            Instant::now() + Duration::from_secs(10),
            "alice".into(),
        );
        request.session_id = Some(SessionId::from(session.to_owned()));
        ToolCallContext::new(request, access).unwrap()
    }

    /// Invokes a tool through the runtime and returns the structured result.
    pub async fn call(&self, name: &str, arguments: Value, session: &str) -> Value {
        let call = ToolCall {
            call_id: ToolCallId::from("call-1".to_owned()),
            name: ToolName::new(name).unwrap(),
            arguments,
        };
        let prepared = match self
            .service
            .prepare(call, self.context(session))
            .await
            .unwrap()
        {
            ToolPreparation::Ready(prepared) => prepared,
            ToolPreparation::Finished(result) => match result.outcome() {
                Err(error) => panic!("the runtime rejected the call: {error}"),
                Ok(outcome) => panic!("the call finished during preparation: {outcome:?}"),
            },
        };
        let result = self.service.invoke(prepared).await.unwrap();
        let Ok(ToolOutcome::Completed(completed)) = result.outcome() else {
            panic!("the tool did not complete: {:?}", result.outcome())
        };
        completed
            .clone()
            .structured
            .expect("the task tools return structured output")
    }
}
