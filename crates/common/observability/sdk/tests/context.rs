const PARENT: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
const JOURNEY: &str = "4bf92f3577b34da6a3ce929d0e0e4737";

#[test]
fn tool_context_is_restored_between_interleaved_future_polls() {
    use agent_observation::{
        Context, ToolObservation, ToolOutcome, enrich, in_turn, inherit_context,
    };
    use opentelemetry::{Context as OtelContext, trace::TraceContextExt};
    use std::task::Poll;

    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let parent = Context::root("agent-core", "agent.turn");
    let left = ToolObservation::start(&parent, "left", Some("Read"));
    let right = ToolObservation::start(&parent, "right", Some("Read"));
    let check = |context: &Context, id: &str| {
        let mut fields = serde_json::Map::new();
        enrich(&mut fields);
        assert_eq!(fields["trace_id"], parent.trace_id());
        assert_eq!(fields["parent_span_id"], parent.span_id());
        assert_eq!(fields["span_id"], context.span_id());
        assert_eq!(fields["tool_call_id"], id);
        assert_eq!(
            OtelContext::current()
                .span()
                .span_context()
                .span_id()
                .to_string(),
            context.span_id()
        );
    };
    let left_context = left.context().unwrap();
    let right_context = right.context().unwrap();
    assert_ne!(left_context.span_id(), right_context.span_id());

    runtime.block_on(in_turn(Some(parent.clone()), async {
        let mut left_pending = true;
        let left_future = in_turn(
            Some(left_context.clone()),
            std::future::poll_fn(|cx| {
                check(&left_context, "left");
                if std::mem::take(&mut left_pending) {
                    cx.waker().wake_by_ref();
                    Poll::Pending
                } else {
                    Poll::Ready(())
                }
            }),
        );
        let mut left_future = std::pin::pin!(left_future);
        std::future::poll_fn(|cx| {
            assert!(left_future.as_mut().poll(cx).is_pending());
            Poll::Ready(())
        })
        .await;
        in_turn(Some(right_context.clone()), async {
            check(&right_context, "right");
            let task = tokio::spawn(inherit_context(async {
                tokio::task::yield_now().await;
                let mut fields = serde_json::Map::new();
                enrich(&mut fields);
                fields
            }));
            let fields = task.await.unwrap();
            assert_eq!(fields["tool_call_id"], "right");
            assert_eq!(fields["span_id"], right_context.span_id());
        })
        .await;
        left_future.await;
        let mut restored = serde_json::Map::new();
        enrich(&mut restored);
        assert_eq!(restored["span_id"], parent.span_id());
        assert!(restored.get("tool_call_id").is_none());
    }));
    left.finish(ToolOutcome::Succeeded, None);
    right.finish(ToolOutcome::Cancelled, Some("TOOL_CANCELLED"));
}

#[test]
fn isolates_concurrent_runs_and_rotates_turns() {
    use agent_observation::*;
    assert!(publication_context(None, None).is_none());
    assert!(publication_context(Some("shared"), None).is_none());
    begin_turn("shared", "one", "one/1");
    let first = for_run("shared", "one").unwrap();
    assert!(publication_context(Some("shared"), Some("unknown")).is_none());
    assert_eq!(
        publication_context(Some("shared"), None).unwrap().span_id(),
        first.span_id()
    );
    begin_turn("shared", "one", "one/1");
    assert_eq!(current("shared").unwrap().span_id(), first.span_id());
    begin_turn("shared", "two", "two/1");
    assert!(current("shared").is_none());
    assert!(publication_context(Some("shared"), None).is_none());
    assert_eq!(
        publication_context(Some("shared"), Some("one"))
            .unwrap()
            .span_id(),
        first.span_id()
    );
    assert_ne!(
        first.trace_id(),
        for_run("shared", "two").unwrap().trace_id()
    );
    begin_turn("shared", "one", "one/2");
    let next = for_run("shared", "one").unwrap();
    assert_eq!(first.trace_id(), next.trace_id());
    assert_ne!(first.span_id(), next.span_id());
    finish_run("shared", "one", "completed");
    assert_eq!(
        publication_context(Some("shared"), Some("one"))
            .unwrap()
            .span_id(),
        next.span_id()
    );
    assert_eq!(current("shared").unwrap().metadata()["operation_id"], "two");
    finish_run("shared", "two", "failed");
    assert!(current("shared").is_none());
}

#[test]
fn distinguish_accepted_and_cancelled_submissions() {
    use agent_observation::*;
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let request = rt.block_on(with_incoming(Some(PARENT), Some(JOURNEY), async {
        incoming()
    }));
    begin_run_with_parent("parent", "p", request);
    begin_turn("parent", "p", "t1");
    let parent = current("parent").unwrap();
    parent
        .register_subagent("child1", "sync", SubagentRelationship::Sync)
        .commit();
    parent
        .register_subagent("child2", "async", SubagentRelationship::Detached)
        .commit();
    drop(parent.register_subagent("child3", "cancelled", SubagentRelationship::Sync));
    finish_run("parent", "p", "completed");
    for child in ["child1", "child2", "child3"] {
        begin_run(child, "run");
    }
    let sync = current("child1").unwrap();
    let background = current("child2").unwrap();
    assert_eq!(sync.trace_id(), parent.trace_id());
    assert_ne!(sync.span_id(), parent.span_id());
    assert_ne!(background.trace_id(), parent.trace_id());
    for (context, expected) in [
        (sync, Some(JOURNEY)),
        (background, Some(JOURNEY)),
        (current("child3").unwrap(), None),
    ] {
        assert!(context.metadata().get("journey_id").is_none());
        let mut fields = serde_json::Map::new();
        rt.block_on(in_turn(Some(context), async { enrich(&mut fields) }));
        assert_eq!(
            fields.get("journey_id").and_then(serde_json::Value::as_str),
            expected
        );
    }
    assert_ne!(current("child3").unwrap().trace_id(), parent.trace_id());
    for child in ["child1", "child2", "child3"] {
        finish_run(child, "run", "completed");
    }
}

#[test]
fn incoming_is_scoped_to_the_submission_and_inherited_by_turns() {
    use agent_observation::*;
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let trace = "4bf92f3577b34da6a3ce929d0e0e4736";
    let parent = format!("00-{trace}-00f067aa0ba902b7-01");
    let journey = "4bf92f3577b34da6a3ce929d0e0e4737";
    let saved = rt.block_on(with_incoming(Some(&parent), Some(journey), async {
        incoming()
    }));
    assert!(incoming().is_none());
    begin_run_with_parent("incoming", "first", saved);
    begin_turn("incoming", "first", "turn");
    let ctx = for_run("incoming", "first").unwrap();
    assert_eq!(ctx.trace_id(), trace);
    let mut fields = serde_json::Map::new();
    rt.block_on(in_turn(Some(ctx.clone()), async { enrich(&mut fields) }));
    assert_eq!(fields["journey_id"], journey);
    assert_eq!(fields["turn_id"], "turn");
    for key in ["session_id", "operation_id", "turn_id"] {
        let mut foreign = serde_json::json!({(key): "different"})
            .as_object()
            .unwrap()
            .clone();
        let before = foreign.clone();
        rt.block_on(in_turn(Some(ctx.clone()), async { enrich(&mut foreign) }));
        assert_eq!(foreign, before, "{key}");
    }
    finish_run("incoming", "first", "completed");
    for invalid in [
        "00-00000000000000000000000000000000-00f067aa0ba902b7-01",
        "00-4bf92f3577b34da6a3ce929d0e0e4736-0000000000000000-01",
        "00-4BF92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
        "ff-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
        "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01-extra",
        "invalid",
    ] {
        assert!(
            rt.block_on(with_incoming(Some(invalid), Some("not-an-id"), async {
                incoming()
            }))
            .is_none(),
            "{invalid}"
        );
    }
}

#[test]
fn replayed_log_uses_the_published_span_and_restores_the_caller() {
    use opentelemetry::{Context, trace::TraceContextExt};
    let before = Context::current().span().span_context().clone();
    let parent = agent_observation::TraceParent::parse(PARENT).unwrap();
    parent.in_scope(|| {
        let current = Context::current();
        let span = current.span();
        assert_eq!(
            span.span_context().trace_id().to_string(),
            parent.trace_id()
        );
        assert_eq!(span.span_context().span_id().to_string(), parent.span_id());
        assert!(span.span_context().is_remote());
    });
    assert_eq!(Context::current().span().span_context(), &before);
}

#[test]
fn server_snapshot_parents_deferred_work_and_preserves_unsampled_context() {
    use agent_observation::*;
    use opentelemetry::trace::TraceContextExt;

    let parent = PARENT.strip_suffix("01").unwrap().to_owned() + "02";
    let response = Context::server(
        "agent-core",
        "POST /sessions/{id}",
        Some(&parent),
        Some("vendor=one"),
        Some(JOURNEY),
    );
    assert_eq!(response.parent_span_id(), Some("00f067aa0ba902b7"));
    assert_eq!(response.tracestate(), Some("vendor=one"));
    assert!(response.traceparent().ends_with("-02"));
    assert_eq!(response.trace_flags(), 2);
    let attempt = response.child("POST", SpanKind::Client);
    assert_eq!(attempt.trace_id(), response.trace_id());
    assert_eq!(attempt.parent_span_id(), Some(response.span_id()));
    assert_eq!(attempt.tracestate(), Some("vendor=one"));
    attempt.in_scope(|| {
        assert_eq!(current_context().unwrap().span_id(), attempt.span_id());
        let mut fields = serde_json::Map::new();
        enrich(&mut fields);
        assert_eq!(fields["trace_flags"].as_u64(), Some(2));
        assert!(
            !opentelemetry::Context::current()
                .span()
                .span_context()
                .is_sampled()
        );
    });
    assert!(current_context().is_none());
    attempt.finish_http(202);
    let saved = response.as_incoming();
    response.finish_http(202);
    begin_run_with_parent("deferred", "run", Some(saved));
    let run = for_run("deferred", "run").unwrap();
    assert_eq!(run.parent_span_id(), Some(response.span_id()));
    assert_eq!(run.trace_id(), response.trace_id());
    assert_eq!(run.tracestate(), Some("vendor=one"));
    finish_run("deferred", "run", "completed");
}

#[test]
fn exported_server_run_turn_and_child_spans_keep_journey_attribute() {
    use agent_observation::{
        Context, SpanKind, begin_run_with_parent, begin_turn, finish_run, for_run,
    };
    use opentelemetry_sdk::{
        error::OTelSdkResult,
        trace::{SdkTracerProvider, SpanData, SpanExporter},
    };
    use std::sync::{Mutex, Once};

    #[derive(Debug)]
    struct Capture;

    static SPANS: Mutex<Vec<SpanData>> = Mutex::new(Vec::new());
    static INSTALL: Once = Once::new();

    impl SpanExporter for Capture {
        async fn export(&self, batch: Vec<SpanData>) -> OTelSdkResult {
            SPANS.lock().unwrap().extend(batch);
            Ok(())
        }
    }

    INSTALL.call_once(|| {
        let provider = SdkTracerProvider::builder()
            .with_simple_exporter(Capture)
            .build();
        agent_observation::install(provider).unwrap();
    });

    let session = "journey-attribute-session";
    let run_id = "journey-attribute-run";
    let turn_id = "journey-attribute-turn";
    let parent = Context::server(
        "agent-core",
        "POST /sessions/{id}",
        Some(PARENT),
        None,
        Some(JOURNEY),
    );
    let trace_id = parent.trace_id().to_owned();
    begin_run_with_parent(session, run_id, Some(parent.as_incoming()));
    begin_turn(session, run_id, turn_id);
    let turn = for_run(session, run_id).unwrap();
    let child = turn.child("model.http", SpanKind::Client);
    child.finish("completed");
    finish_run(session, run_id, "completed");
    parent.finish("completed");

    let captured = SPANS.lock().unwrap();
    let spans = captured
        .iter()
        .filter(|span| span.span_context.trace_id().to_string() == trace_id)
        .collect::<Vec<_>>();
    for name in [
        "POST /sessions/{id}",
        "agent.run",
        "agent.turn",
        "model.http",
    ] {
        let span = spans
            .iter()
            .find(|span| span.name == name)
            .unwrap_or_else(|| {
                panic!(
                    "missing exported span {name:?}; exported: {:?}",
                    spans
                        .iter()
                        .map(|span| span.name.as_ref())
                        .collect::<Vec<_>>()
                )
            });
        let journey = span
            .attributes
            .iter()
            .find(|attribute| attribute.key.as_str() == "journey_id")
            .map(|attribute| attribute.value.to_string());
        assert_eq!(journey.as_deref(), Some(JOURNEY), "span {name:?}");
    }
}
