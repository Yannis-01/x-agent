//! Real service calls and SDK exports. The provider is local to this test binary.
#[path = "support/runtime.rs"]
mod support;

use agent_observation::{Context, current_context, in_turn};
use opentelemetry_sdk::{
    error::OTelSdkResult,
    trace::{SdkTracerProvider, SpanData, SpanExporter},
};
use serde_json::json;
use std::sync::{Arc, Mutex, Once};
use support::{Fixture, call, options, raw_text, slots, tool};
use tool_execution_contracts::{
    ToolBodyOutput, ToolCallContext, ToolCatalog, ToolDefinition, ToolGateway,
    ToolInvocationResult, ToolOutcome, ToolPreparation, ToolPreparedCall, ToolRuntimeError,
    ToolRuntimeService,
};

#[derive(Debug)]
struct Capture;
static SPANS: Mutex<Vec<SpanData>> = Mutex::new(Vec::new());

impl SpanExporter for Capture {
    async fn export(&self, batch: Vec<SpanData>) -> OTelSdkResult {
        SPANS
            .lock()
            .unwrap()
            .extend(batch.into_iter().filter(|s| s.name == "agent.tool.call"));
        Ok(())
    }
}

fn turn(run: &str) -> Context {
    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| {
        let provider = SdkTracerProvider::builder()
            .with_simple_exporter(Capture)
            .build();
        agent_observation::install(provider).unwrap();
    });
    agent_observation::begin_turn("session", run, "turn-1");
    agent_observation::for_run("session", run).unwrap()
}

fn attribute(span: &SpanData, key: &str) -> Option<String> {
    span.attributes
        .iter()
        .find(|kv| kv.key.as_str() == key)
        .map(|kv| kv.value.to_string())
}

fn spans(parent: &Context) -> Vec<SpanData> {
    SPANS
        .lock()
        .unwrap()
        .iter()
        .filter(|s| s.span_context.trace_id().to_string() == parent.trace_id())
        .cloned()
        .collect()
}

fn register(f: &Fixture, definition: ToolDefinition) {
    f.context
        .get::<ToolRuntimeService>()
        .unwrap()
        .call(|service, _| service.register(&f.authority.root_scope(), definition, options()))
        .unwrap()
        .unwrap();
}

async fn ready(f: &Fixture, name: &str, id: &str) -> ToolPreparedCall {
    let mut request = call(
        name,
        json!({"command":"cat /private/input", "token":"private-credential"}),
    );
    request.call_id = id.into();
    let context = f.addressed_context();
    let preparation = f
        .context
        .get::<ToolRuntimeService>()
        .unwrap()
        .call_async(|service, _| async move { service.prepare(request, context).await })
        .await
        .unwrap()
        .unwrap();
    let ToolPreparation::Ready(prepared) = preparation else {
        panic!("expected a prepared call")
    };
    prepared
}

async fn invoke(f: &Fixture, prepared: ToolPreparedCall) -> Arc<ToolInvocationResult> {
    f.context
        .get::<ToolRuntimeService>()
        .unwrap()
        .call_async(|service, _| async move { service.invoke(prepared).await })
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn parallel_owners_keep_distinct_children_of_the_preparing_turn() {
    let parent = turn("parallel");
    let f = Fixture::new(2).await;
    register(
        &f,
        tool(
            "read",
            Arc::new(|execution| {
                Box::pin(async move {
                    tokio::task::yield_now().await;
                    let mut fields = serde_json::Map::new();
                    agent_observation::enrich(&mut fields);
                    assert_eq!(
                        fields["tool_call_id"],
                        execution.prepared().call().call_id.as_str()
                    );
                    Ok(raw_text(current_context().unwrap().span_id()))
                })
            }),
        ),
    );
    let (left, right) = in_turn(Some(parent.clone()), async {
        let calls = tokio::join!(ready(&f, "read", "left"), ready(&f, "read", "right"));
        assert_eq!(current_context().unwrap().span_id(), parent.span_id());
        calls
    })
    .await;
    assert!(spans(&parent).is_empty());
    // Invoking from outside the turn must neither reparent nor start a second span.
    let (first, second, replay) = tokio::join!(
        invoke(&f, left.clone()),
        invoke(&f, right),
        invoke(&f, left)
    );
    assert!(Arc::ptr_eq(&first, &replay));
    assert!(current_context().is_none());
    let exported = spans(&parent);
    assert_eq!(exported.len(), 2);
    assert_ne!(
        exported[0].span_context.span_id(),
        exported[1].span_context.span_id()
    );
    for (id, result) in [("left", first), ("right", second)] {
        let span = exported
            .iter()
            .find(|s| attribute(s, "tool_call_id").as_deref() == Some(id))
            .unwrap();
        let Ok(ToolOutcome::Completed(output)) = result.outcome() else {
            panic!("expected success")
        };
        assert_eq!(output.content, span.span_context.span_id().to_string());
        assert_eq!(span.parent_span_id.to_string(), parent.span_id());
        assert_eq!(attribute(span, "session_id").as_deref(), Some("session"));
        assert_eq!(attribute(span, "operation_id").as_deref(), Some("parallel"));
        assert_eq!(attribute(span, "turn_id").as_deref(), Some("turn-1"));
        assert_eq!(attribute(span, "tool_name").as_deref(), Some("read"));
        assert_eq!(attribute(span, "outcome").as_deref(), Some("succeeded"));
        assert_eq!(attribute(span, "error_code"), None);
    }
    agent_observation::finish_run("session", "parallel", "succeeded");
    f.fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn reports_only_closed_outcomes_for_errors_denials_and_abandoned_preparations() {
    let parent = turn("failures");
    let f = Fixture::new(2).await;
    let failure = ToolRuntimeError::Execution {
        detail: "private-output".into(),
    };
    let denial = ToolBodyOutput::Denied {
        reason: "private-reason".into(),
        code: Some("private-code".into()),
    };
    for (name, outcome) in [("fail", Err(failure)), ("deny", Ok(denial))] {
        let executor: tool_execution_contracts::ToolExecutor =
            Arc::new(move |_| Box::pin(std::future::ready(outcome.clone())));
        register(&f, tool(name, executor));
    }
    in_turn(Some(parent.clone()), async {
        invoke(&f, ready(&f, "fail", "failed").await).await;
        invoke(&f, ready(&f, "deny", "/private/id").await).await;
        drop(ready(&f, "fail", "abandoned").await);
        slots(&f.host, 0).await;
    })
    .await;
    let exported = spans(&parent);
    assert_eq!(exported.len(), 3);
    for (id, outcome, code) in [
        ("failed", "failed", "TOOL_REPORTED_ERROR"),
        ("redacted", "rejected", "TOOL_REJECTED"),
        ("abandoned", "cancelled", "TOOL_CANCELLED"),
    ] {
        let span = exported
            .iter()
            .find(|s| attribute(s, "tool_call_id").as_deref() == Some(id))
            .unwrap();
        assert_eq!(attribute(span, "outcome").as_deref(), Some(outcome));
        assert_eq!(attribute(span, "error_code").as_deref(), Some(code));
        assert!(!format!("{span:?}").contains("private"));
    }
    agent_observation::finish_run("session", "failures", "failed");
    f.fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn precheck_and_engine_rejections_each_use_only_the_explicit_parent() {
    let parent = turn("precheck");
    let f = Fixture::new(1).await;
    let service = f.context.get::<ToolRuntimeService>().unwrap();
    for (name, context) in [("unscoped", None), ("scoped", Some(parent.clone()))] {
        let unresolved = ToolCallContext::unresolved(f.call_context().request().clone()).unwrap();
        let request = call(name, json!({}));
        let result = service
            .call_async(|service, _| async move {
                in_turn(context, service.prepare(request, unresolved)).await
            })
            .await
            .unwrap();
        assert!(matches!(result, Err(ToolRuntimeError::NotVisible { .. })));
    }
    let context = f.call_context();
    let result = in_turn(
        Some(parent.clone()),
        service.call_async(|service, _| async move {
            service.prepare(call("missing", json!({})), context).await
        }),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(matches!(result, ToolPreparation::Finished(_)));
    let exported = spans(&parent);
    assert_eq!(exported.len(), 2);
    assert_eq!(
        attribute(&exported[0], "error_code").as_deref(),
        Some("TOOL_REJECTED")
    );
    assert_eq!(
        attribute(&exported[1], "error_code").as_deref(),
        Some("TOOL_NOT_REGISTERED")
    );
    assert!(
        exported
            .iter()
            .all(|s| attribute(s, "outcome").as_deref() == Some("rejected"))
    );
    assert!(
        !SPANS
            .lock()
            .unwrap()
            .iter()
            .any(|s| attribute(s, "tool_name").as_deref() == Some("unscoped"))
    );
    agent_observation::finish_run("session", "precheck", "failed");
    f.fiber.dispose().await.unwrap();
}
