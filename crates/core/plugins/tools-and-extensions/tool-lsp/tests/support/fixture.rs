#![allow(dead_code)]
use codeagent_plugin_observability_service::{OperationRecordLimits, OperationRecordsHost};
use codeagent_plugin_tool_runtime::{
    ToolRuntimeHost, ToolRuntimeLimits, ToolRuntimeProviderPlugin,
};
use cordis_plugin_sdk::*;
use core_contracts::CallContext;
use observability_service_contracts::OperationRecorder;
use std::{
    num::NonZeroUsize,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use tool_execution_contracts::*;

fn limits() -> ToolRuntimeLimits {
    let n = |v| NonZeroUsize::new(v).unwrap();
    ToolRuntimeLimits {
        max_json_depth: n(32),
        cancellation_poll: Duration::from_millis(2),
        progress_interval: Duration::from_millis(20),
        governance_timeout: Some(Duration::from_secs(2)),
    }
}

fn recorder() -> OperationRecorder {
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

pub struct Fixture {
    pub authority: Arc<ToolAuthority>,
    pub service: Arc<ToolRuntimeService>,
    pub context: Context,
    pub main: PathBuf,
    runtime_owner: FiberHandle,
}
impl Fixture {
    pub async fn new() -> Self {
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
        let context = runtime.context();
        let runtime_owner = context
            .spawn(PreparedPlugin::prepare(ToolRuntimeProviderPlugin, host).unwrap())
            .await
            .unwrap();
        let service = lookup::<ToolRuntimeService>(&context).unwrap();
        Self {
            authority,
            service,
            context,
            main: PathBuf::from(if cfg!(windows) { "C:\\work" } else { "/work" }),
            runtime_owner,
        }
    }
    pub async fn close(self) {
        self.runtime_owner.dispose().await.unwrap();
    }
    pub fn policy(&self) -> ToolAccessPolicy {
        ToolAccessPolicy::new(
            self.authority
                .caller("caller".into(), "session".into(), vec![])
                .unwrap(),
            self.authority.root_scope(),
            None,
            Default::default(),
        )
        .unwrap()
    }
    pub fn call_context(&self) -> ToolCallContext {
        let mut request = CallContext::new(
            "request".into(),
            "trace".into(),
            Instant::now() + Duration::from_secs(5),
            "subject".into(),
        );
        request.session_id = Some("session".into());
        ToolCallContext::new(request, self.policy()).unwrap()
    }
    pub fn registration(&self) -> ToolRegistrationOptions {
        ToolRegistrationOptions::new(
            ToolRegistrationOwner::new(),
            ToolSourceId::new("test/lsp").unwrap(),
        )
    }
    pub async fn invoke(&self, call: ToolCall) -> Arc<ToolInvocationResult> {
        match self
            .service
            .prepare(call, self.call_context())
            .await
            .unwrap()
        {
            ToolPreparation::Ready(prepared) => self.service.invoke(prepared).await.unwrap(),
            ToolPreparation::Finished(result) => result,
        }
    }
}

pub fn lookup<S: Service>(context: &Context) -> Option<Arc<S>> {
    let service = context.get::<S>().ok()?;
    Some(Arc::clone(service.trace(context.clone()).original()))
}
pub fn call(name: &str, arguments: serde_json::Value) -> ToolCall {
    ToolCall {
        call_id: "call".into(),
        name: ToolName::new(name).unwrap(),
        arguments,
    }
}
pub fn result(invocation: &Arc<ToolInvocationResult>) -> &ToolResult {
    match invocation.outcome() {
        Ok(ToolOutcome::Completed(result)) => result,
        other => panic!("expected Completed, got {other:?}"),
    }
}
