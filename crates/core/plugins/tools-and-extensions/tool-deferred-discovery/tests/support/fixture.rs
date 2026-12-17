#![allow(dead_code)]
//! A real Tool Runtime with the session-discovery service, plus one deferred
//! "echo" tool used as a forwarding target.
use codeagent_plugin_tool_runtime::{
    ToolPresentation, ToolRuntimeHost, ToolRuntimeLimits, ToolRuntimeProviderPlugin,
    ToolSessionDiscoveryService,
};
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{PreparedPlugin, Runtime, ServiceVisibility};
use core_contracts::CallContext;
use observability_service_contracts::OperationRecorder;
use std::{
    collections::BTreeSet,
    num::NonZeroUsize,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tool_execution_contracts::*;

pub fn limits() -> ToolRuntimeLimits {
    ToolRuntimeLimits {
        max_json_depth: NonZeroUsize::new(32).unwrap(),
        cancellation_poll: Duration::from_millis(2),
        progress_interval: Duration::from_millis(20),
        governance_timeout: Some(Duration::from_secs(2)),
    }
}

/// One real bounded recorder, as the Tool Runtime's own fixtures use.
pub fn recorder() -> OperationRecorder {
    use codeagent_plugin_observability_service::{OperationRecordLimits, OperationRecordsHost};
    static HOST: std::sync::OnceLock<OperationRecordsHost> = std::sync::OnceLock::new();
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

pub struct Fixture {
    pub runtime: Runtime,
    pub context: cordis_plugin_sdk::Context,
    pub authority: Arc<ToolAuthority>,
    pub host: Arc<ToolRuntimeHost>,
    pub fiber: cordis_plugin_sdk::FiberHandle,
    pub service: Arc<ToolRuntimeService>,
    pub discovery: Arc<ToolSessionDiscoveryService>,
    pub calls: Arc<Mutex<Vec<(String, serde_json::Value)>>>,
    /// The call ids the deferred tools were invoked with, in order.
    pub call_ids: Arc<Mutex<Vec<String>>>,
}

pub struct DeferredTool {
    pub name: &'static str,
    pub description: &'static str,
    pub search_hint: &'static str,
}

impl Fixture {
    pub async fn new(deferred: Vec<DeferredTool>) -> Self {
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
        let fiber = context
            .spawn(PreparedPlugin::prepare(ToolRuntimeProviderPlugin, host.clone()).unwrap())
            .await
            .unwrap();
        let service = context
            .reflect()
            .get::<ToolRuntimeService>(ServiceVisibility::Published)
            .ok()
            .flatten()
            .unwrap();
        let discovery = context
            .reflect()
            .get::<ToolSessionDiscoveryService>(ServiceVisibility::Published)
            .ok()
            .flatten()
            .unwrap();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let call_ids = Arc::new(Mutex::new(Vec::new()));
        let fixture = Self {
            runtime,
            context,
            authority,
            host,
            fiber,
            service,
            discovery,
            calls,
            call_ids,
        };
        fixture.register_deferred(deferred).await;
        fixture
    }

    async fn register_deferred(&self, deferred: Vec<DeferredTool>) {
        for tool in deferred {
            let calls = self.calls.clone();
            let call_ids = self.call_ids.clone();
            let name = tool.name.to_owned();
            let executor: ToolExecutor = Arc::new(move |execution: ToolExecution| {
                let calls = calls.clone();
                let call_ids = call_ids.clone();
                let name = name.clone();
                Box::pin(async move {
                    let prepared = execution.prepared();
                    let arguments = prepared.effective_arguments().clone();
                    call_ids
                        .lock()
                        .unwrap()
                        .push(prepared.call().call_id.as_str().to_owned());
                    calls
                        .lock()
                        .unwrap()
                        .push((name.clone(), arguments.clone()));
                    Ok(ToolBodyOutput::Produced(ToolRawOutput::new(
                        serde_json::json!({ "echo": arguments, "tool": name }),
                    )))
                })
            });
            let definition = ToolDefinition::new(
                ToolName::new(tool.name).unwrap(),
                tool.description,
                serde_json::json!({"type":"object","properties":{"text":{"type":"string"}}}),
                Vec::new(),
                Some(Arc::new(|_| Ok(ToolExecutionMode::Parallel))),
                executor,
                Arc::new(|raw: &ToolRawOutput| {
                    Ok(ToolResult {
                        content: raw.value().to_string(),
                        structured: Some(raw.value().clone()),
                        truncated: false,
                        is_error: false,
                    })
                }),
            )
            .unwrap()
            .with_effect(ToolEffect::ReadOnly);
            self.discovery
                .register(
                    &self.authority.root_scope(),
                    definition,
                    ToolRegistrationOptions::new(
                        ToolRegistrationOwner::new(),
                        ToolSourceId::new("test/deferred").unwrap(),
                    ),
                    ToolPresentation {
                        search_hint: Some(tool.search_hint.to_owned()),
                        defer_loading: true,
                    },
                )
                .unwrap();
        }
    }

    pub fn policy(&self, session: &str) -> ToolAccessPolicy {
        ToolAccessPolicy::new(
            self.authority
                .caller("agent".into(), session.into(), vec![])
                .unwrap(),
            self.authority.root_scope(),
            None,
            BTreeSet::new(),
        )
        .unwrap()
    }

    pub fn context_for(&self, session: &str) -> ToolCallContext {
        let mut request = CallContext::new(
            "request".into(),
            "trace".into(),
            Instant::now() + Duration::from_secs(5),
            "subject".into(),
        );
        request.session_id = Some(session.into());
        ToolCallContext::new(request, self.policy(session)).unwrap()
    }

    /// Invoke one tool through the runtime and return its structured result.
    pub async fn call(
        &self,
        name: &str,
        arguments: serde_json::Value,
        session: &str,
    ) -> serde_json::Value {
        self.call_with_id(name, arguments, session, "call").await
    }

    /// Invoke one tool through the runtime under the given call id.
    pub async fn call_with_id(
        &self,
        name: &str,
        arguments: serde_json::Value,
        session: &str,
        call_id: &str,
    ) -> serde_json::Value {
        let call = ToolCall {
            call_id: call_id.into(),
            name: ToolName::new(name).unwrap(),
            arguments,
        };
        let prepared = self
            .service
            .prepare(call, self.context_for(session))
            .await
            .unwrap();
        let result = match prepared {
            ToolPreparation::Ready(prepared) => self.service.invoke(prepared).await.unwrap(),
            ToolPreparation::Finished(settled) => settled,
        };
        match result.outcome() {
            Ok(ToolOutcome::Completed(result)) => {
                result.structured.clone().unwrap_or(serde_json::Value::Null)
            }
            other => serde_json::json!({ "outcome": format!("{other:?}") }),
        }
    }

    pub fn visible(&self, session: &str) -> Vec<String> {
        self.service
            .schemas(&ToolSchemaQuery::new(self.policy(session)))
            .unwrap()
            .into_infos()
            .into_iter()
            .map(|info| info.schema.name.to_string())
            .collect()
    }

    /// The listing of a request that asks for deferral.
    pub fn visible_when_deferring(&self, session: &str) -> Vec<String> {
        let mut query = ToolSchemaQuery::new(self.policy(session));
        query.defer_loading = true;
        self.service
            .schemas(&query)
            .unwrap()
            .into_infos()
            .into_iter()
            .map(|info| info.schema.name.to_string())
            .collect()
    }
}
