//! A real tool runtime plus the task tools, driven through the published service.

use codeagent_plugin_observability_service::{OperationRecordLimits, OperationRecordsHost};
use codeagent_plugin_tool_runtime::{
    ToolRuntimeHost, ToolRuntimeLimits, ToolRuntimeProviderPlugin,
};
use codeagent_plugin_tool_task::{TaskToolConfig, TaskToolPlugin};
use cordis_plugin_sdk::{PreparedPlugin, Runtime, ServiceVisibility, sdk::PropertyContextExt};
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
    _runtime: Runtime,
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
