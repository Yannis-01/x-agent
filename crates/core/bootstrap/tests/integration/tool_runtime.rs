use cordis_rs::{InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext, ResourceError};
use core_bootstrap::LocalService;
use core_contracts::CallContext;
use std::{convert::Infallible, future::ready, sync::Arc, time::Duration};
use tool_execution_contracts::{
    PreToolDecision, ToolBeforeEvent, ToolCall, ToolCallContext, ToolCatalog, ToolDefinition,
    ToolGateway, ToolName, ToolOutcome, ToolPreparation, ToolRegistrationOptions, ToolRuntimeError,
};

fn definition(name: &str) -> ToolDefinition {
    ToolDefinition::new(
        ToolName::new(name).unwrap(),
        "Startup smoke tool",
        serde_json::json!({"type": "object"}),
        vec![],
        None,
        Arc::new(|execution| {
            Box::pin(async move {
                Ok(tool_execution_contracts::ToolBodyOutput::Produced(
                    tool_execution_contracts::ToolRawOutput::new(serde_json::Value::String(
                        execution.prepared().effective_arguments().to_string(),
                    )),
                ))
            })
        }),
        Arc::new(|raw| {
            raw.value()
                .as_str()
                .map(tool_execution_contracts::ToolResult::text)
                .ok_or_else(|| ToolRuntimeError::Execution {
                    detail: "expected text".into(),
                })
        }),
    )
    .unwrap()
}

/// A public listener, mounted after startup through an ordinary plugin, that
/// denies every call. This is the shape the permission module uses.
struct DenyAll;
impl Plugin for DenyAll {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = ResourceError;
    fn name(&self) -> &str {
        "test.deny-all"
    }
    fn prepare(&self, (): ()) -> Result<(), Infallible> {
        Ok(())
    }
    fn inject(&self, _: &()) -> InjectSpec {
        InjectSpec::none()
    }
    async fn apply(&self, context: PluginRunContext, (): &()) -> Result<(), ResourceError> {
        context.on(Listener::<ToolBeforeEvent>::around(|_, _, _| {
            Box::pin(async move {
                Ok(PreToolDecision::Deny {
                    code: None,
                    reason: "denied by test policy".into(),
                })
            })
        })
        .options(ListenerOptions::global().prepend()))?;
        Ok(())
    }
}

#[tokio::test]
async fn startup_keeps_web_search_invisible_without_a_configured_provider() {
    let service_data = tempfile::tempdir().unwrap();
    let mut service = LocalService::open(
        &service_data.path().canonicalize().unwrap(),
        "127.0.0.1:0".parse().unwrap(),
        "local-test-token",
    )
    .await
    .unwrap();
    let runtime = service
        .tool_runtime()
        .expect("Core mounted the tool runtime");
    let access = tool_execution_contracts::ToolAccessPolicy::new(
        runtime
            .authority
            .caller("agent".into(), "session".into(), vec![])
            .unwrap(),
        runtime.authority.root_scope(),
        None,
        Default::default(),
    )
    .unwrap();
    let catalog = &runtime.service;
    let lookup = |name: &str| {
        catalog
            .lookup(&ToolName::new(name).unwrap(), &access)
            .expect("catalog lookup")
            .is_some()
    };
    assert!(
        !lookup("WebSearch"),
        "WebSearch must stay invisible when no provider is configured"
    );
    // The visibility is not a registration-order race: give the tracking
    // task a chance to run and check again.
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    assert!(!lookup("WebSearch"));
    assert!(
        lookup("WebFetch"),
        "WebFetch has no backend precondition and stays visible"
    );
}

#[tokio::test]
async fn startup_mounts_tool_runtime_and_public_listener_can_deny_until_shutdown() {
    let service_data = tempfile::tempdir().unwrap();
    let mut service = LocalService::open(
        &service_data.path().canonicalize().unwrap(),
        "127.0.0.1:0".parse().unwrap(),
        "local-test-token",
    )
    .await
    .unwrap();
    let runtime = service
        .tool_runtime()
        .expect("Core mounted the tool runtime");
    let scope = runtime.authority.root_scope();
    let access = tool_execution_contracts::ToolAccessPolicy::new(
        runtime
            .authority
            .caller("agent".into(), "session".into(), vec![])
            .unwrap(),
        scope.clone(),
        None,
        Default::default(),
    )
    .unwrap();
    let glob = runtime
        .service
        .lookup(&ToolName::new("Glob").unwrap(), &access)
        .expect("catalog lookup");
    assert!(glob.is_some(), "Glob was not mounted at startup");
    runtime
        .service
        .register(
            &scope,
            definition("smoke"),
            ToolRegistrationOptions::new(
                tool_execution_contracts::ToolRegistrationOwner::new(),
                tool_execution_contracts::ToolSourceId::new("test/smoke").unwrap(),
            ),
        )
        .unwrap();

    // The permission module is mounted at startup and answers Ask for an
    // unknown session; the approval plugin would then wait for a human reply.
    // Prepend a Deny listener so the before stage settles without ask.
    service
        .mount_plugin("test.deny-all".into(), DenyAll, ())
        .await
        .unwrap();

    let mut request = CallContext::new(
        "request".into(),
        "trace".into(),
        std::time::Instant::now() + Duration::from_secs(3),
        "subject".into(),
    );
    request.session_id = Some("session".into());
    let context = ToolCallContext::new(request, access.clone()).unwrap();
    let call = ToolCall {
        call_id: "c1".into(),
        name: ToolName::new("smoke").unwrap(),
        arguments: serde_json::json!({"x": 1}),
    };
    let prepared = match runtime.service.prepare(call, context).await.unwrap() {
        ToolPreparation::Ready(prepared) => prepared,
        ToolPreparation::Finished(result) => {
            panic!("before stage finished early: {:?}", result.outcome())
        }
    };
    let denied = runtime.service.invoke(prepared).await.unwrap();
    assert!(
        matches!(denied.outcome(), Ok(ToolOutcome::Denied { .. })),
        "actual: {:?}",
        denied.outcome()
    );

    service.serve_until(ready(())).await.unwrap();
    let stale = runtime
        .service
        .lookup(&ToolName::new("smoke").unwrap(), &access);
    assert!(stale.is_err(), "lookup after shutdown: {:?}", stale.err());
}
