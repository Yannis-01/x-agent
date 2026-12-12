//! Exercise Cordis delivery, deactivation, and the actual OTLP/HTTP payload.
mod support;

use agent_runtime_contracts::{
    execution_and_scheduling::{LoopErrorReason, LoopOutcome},
    services::execution_and_scheduling::events::LlmReplyOutcome,
};
use codeagent_plugin_otel_telemetry::{Activation, Config, Factory, OtelTelemetryPlugin};
use cordis_plugin_sdk::Runtime;
use opentelemetry_proto::tonic::{
    collector::trace::v1::ExportTraceServiceRequest,
    common::v1::any_value::Value,
    trace::v1::{Span, status::StatusCode},
};
use prost::Message;
use std::{collections::HashSet, time::Duration};
use support::{PRIVATE, Run};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
};

async fn receive(stream: TcpStream) -> Vec<Span> {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).await.unwrap();
    assert_eq!(line, "POST /tenant/collector/v1/traces HTTP/1.1\r\n");
    let mut headers = std::collections::HashMap::new();
    loop {
        line.clear();
        reader.read_line(&mut line).await.unwrap();
        if line == "\r\n" {
            break;
        }
        let (key, value) = line.split_once(':').unwrap();
        headers.insert(key.to_ascii_lowercase(), value.trim().to_owned());
    }
    assert_eq!(headers["authorization"], "Basic cGs6c2s=");
    assert_eq!(headers["content-type"], "application/x-protobuf");
    let mut body = vec![0; headers["content-length"].parse().unwrap()];
    reader.read_exact(&mut body).await.unwrap();
    // Message and approval keys include PRIVATE. Check the raw request, not just decoded tags.
    for secret in [PRIVATE, "call+7", "call|7"] {
        assert!(!body.windows(secret.len()).any(|s| s == secret.as_bytes()));
        assert!(headers.values().all(|value| !value.contains(secret)));
    }
    let request = ExportTraceServiceRequest::decode(body.as_slice()).unwrap();
    reader.get_mut().write_all(
        b"HTTP/1.1 200 OK\r\nContent-Type: application/x-protobuf\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    ).await.unwrap();
    request
        .resource_spans
        .into_iter()
        .flat_map(|resource| resource.scope_spans)
        .flat_map(|scope| scope.spans)
        .collect()
}

// Serve every batch until Cordis confirms retirement, without sleeping for a flush interval.
async fn drain(activation: Activation, listener: TcpListener) -> Vec<Span> {
    tokio::time::timeout(Duration::from_secs(8), async {
        let mut spans = Vec::new();
        let shutdown = activation.deactivate();
        tokio::pin!(shutdown);
        loop {
            tokio::select! {
                result = &mut shutdown => {
                    result.unwrap();
                    return spans;
                }
                accepted = listener.accept() => {
                    spans.extend(receive(accepted.unwrap().0).await);
                }
            }
        }
    })
    .await
    .expect("deactivation stalled")
}

fn attribute<'a>(span: &'a Span, key: &str) -> Option<&'a Value> {
    span.attributes
        .iter()
        .find(|a| a.key == key)?
        .value
        .as_ref()?
        .value
        .as_ref()
}

fn text<'a>(span: &'a Span, key: &str) -> &'a str {
    let Some(Value::StringValue(value)) = attribute(span, key) else {
        panic!("{} missing {key}", span.name)
    };
    value
}

fn child(span: &Span, parent: &Span) {
    assert_eq!(span.trace_id, parent.trace_id);
    assert_eq!(span.parent_span_id, parent.span_id);
}

fn result(span: &Span, outcome: &str, status: StatusCode) {
    assert_eq!(text(span, "codeagent.outcome"), outcome);
    assert_eq!(span.status.as_ref().unwrap().code(), status);
}

fn count(span: &Span, key: &str, expected: i64) {
    assert_eq!(attribute(span, key), Some(&Value::IntValue(expected)));
}

fn by_run<'a>(spans: &'a [Span], run: &str, name: &str) -> &'a Span {
    spans
        .iter()
        .find(|s| s.name == name && text(s, "codeagent.run.id") == run)
        .unwrap_or_else(|| panic!("missing {run} {name}"))
}

async fn mount() -> (Runtime, Activation, TcpListener) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!(
        "http://{}/tenant/collector/v1/traces",
        listener.local_addr().unwrap()
    );
    let config = Config::from_lookup(|key| match key {
        "CODEAGENT_OTEL_ENABLED" => Some("true".into()),
        "CODEAGENT_OTEL_TRACES_ENDPOINT" => Some(endpoint.clone()),
        "CODEAGENT_OTEL_HEADERS" => Some(r#"{"Authorization":"Basic cGs6c2s="}"#.into()),
        _ => None,
    })
    .unwrap()
    .unwrap();
    let host = Runtime::new(tokio::runtime::Handle::current());
    let ctx = host.context();
    let activation = Factory
        .activate(&ctx, OtelTelemetryPlugin, config)
        .await
        .unwrap();

    (host, activation, listener)
}

#[tokio::test]
async fn untagged_runs_keep_independent_roots_with_model_tool_and_approval() {
    let (host, activation, listener) = mount().await;
    let ctx = host.context();
    let first = Run::untagged(&ctx, "chat", "one");
    let other = Run::untagged(&ctx, "worker", "two");
    first.start_reply(1);
    first.finish_reply(1, LlmReplyOutcome::Completed);
    other.rejected_tool("call+7");
    first.end(LoopOutcome::Completed);
    Run::untagged(&ctx, "chat", "three").end(LoopOutcome::Completed);
    other.end(LoopOutcome::Completed);
    let spans = drain(activation, listener).await;
    assert_eq!(spans.len(), 6);
    let mut traces = HashSet::new();
    for (run, session) in [("one", "chat"), ("two", "worker"), ("three", "chat")] {
        let find = |name: &str| by_run(&spans, run, name);
        let root = find("agent.run");
        assert!(root.parent_span_id.is_empty());
        assert!(traces.insert(&root.trace_id));
        assert_eq!(text(root, "session.id"), session);
        if run == "one" {
            child(find("model.reply"), root);
        } else if run == "two" {
            child(find("tool.call"), root);
            child(find("permission.request"), find("tool.call"));
            result(find("tool.call"), "rejected", StatusCode::Unset);
            result(find("permission.request"), "rejected", StatusCode::Unset);
        }
    }
}

#[tokio::test]
async fn model_phase_contains_its_reply_and_records_failure_before_a_reply() {
    let (host, activation, listener) = mount().await;
    let ctx = host.context();
    let run = Run::untagged(&ctx, "chat", "multi");
    run.before_model("turn/1");
    tokio::time::sleep(Duration::from_millis(3)).await;
    run.start_reply(1);
    let reason = PRIVATE.into();
    run.finish_reply(1, LlmReplyOutcome::Abandoned { reason });
    run.start_reply(2);
    run.finish_reply(2, LlmReplyOutcome::Completed);
    run.after_model("turn/1", None);
    run.before_model("turn/2");
    run.after_model("turn/2", Some(LoopErrorReason::InvalidRequest));
    run.end_after(LoopOutcome::Failed, 2);

    let spans = drain(activation, listener).await;
    assert_eq!(spans.len(), 5);
    let root = by_run(&spans, "multi", "agent.run");
    result(root, "failed", StatusCode::Error);
    count(root, "codeagent.run.turns", 2);
    count(root, "codeagent.run.model_requests", 1);
    let phase = |turn: &str| {
        spans
            .iter()
            .find(|s| s.name == "model.phase" && text(s, "codeagent.turn.id") == turn)
            .unwrap()
    };
    let first = phase("turn/1");
    child(first, root);
    let mut replies = spans.iter().filter(|s| s.name == "model.reply");
    for (outcome, status) in [
        ("abandoned", StatusCode::Unset),
        ("completed", StatusCode::Ok),
    ] {
        let reply = replies.next().unwrap();
        child(reply, first);
        result(reply, outcome, status);
    }
    assert_eq!(text(first, "codeagent.outcome"), "completed");
    assert!(attribute(first, "gen_ai.operation.name").is_none());
    count(first, "codeagent.model.replies", 2);
    count(first, "codeagent.model.abandoned", 1);
    assert!(matches!(
        attribute(first, "codeagent.model.first_reply_wait_ms"),
        Some(Value::DoubleValue(ms)) if ms.is_finite() && *ms > 0.0
    ));
    let failed = phase("turn/2");
    child(failed, root);
    result(failed, "failed", StatusCode::Error);
    assert_eq!(text(failed, "codeagent.model.error"), "invalid_request");
    count(failed, "codeagent.model.replies", 0);
    assert!(attribute(failed, "codeagent.model.first_reply_wait_ms").is_none());
}

#[tokio::test]
async fn unloading_exports_two_runs_and_preserves_parallel_child_traces() {
    let (host, activation, listener) = mount().await;
    let ctx = host.context();
    let first = Run::start(&ctx, "chat", "first", None);
    first.start_reply(1);
    first.finish_reply(1, LlmReplyOutcome::Completed);
    first.rejected_tool("call|7");
    let left = Run::start(&ctx, "worker-a", "left", Some("chat"));
    let right = Run::start(&ctx, "worker-b", "right", Some("chat"));
    // Both children use the same turn/message identifiers. The second child outlives its parent.
    left.start_reply(1);
    right.start_reply(1);
    left.finish_reply(1, LlmReplyOutcome::Completed);
    left.end(LoopOutcome::Completed);
    first.end(LoopOutcome::Completed);
    let second = Run::start(&ctx, "chat", "second", None);
    let error = PRIVATE.into();
    right.finish_reply(1, LlmReplyOutcome::Failed { error });
    right.end(LoopOutcome::Failed);
    second.end(LoopOutcome::Completed);

    let spans = drain(activation, listener).await;
    assert_eq!(spans.len(), 9);
    let mut ids = HashSet::new();
    for span in &spans {
        assert_eq!(text(span, "session.id"), "chat");
        assert_eq!(span.trace_id.len(), 16);
        assert_ne!(span.trace_id, [0; 16]);
        assert_eq!(span.span_id.len(), 8);
        assert_ne!(span.span_id, [0; 8]);
        assert!(ids.insert(&span.span_id));
        assert!(
            span.start_time_unix_nano > 0 && span.end_time_unix_nano >= span.start_time_unix_nano
        );
    }
    let find = |run: &str, name: &str| by_run(&spans, run, name);
    let root = find("first", "agent.run");
    let next = find("second", "agent.run");
    assert!(root.parent_span_id.is_empty() && next.parent_span_id.is_empty());
    assert_ne!(root.trace_id, next.trace_id);
    count(root, "codeagent.run.prompt_tokens", 13);

    let reply = find("first", "model.reply");
    let tool = find("first", "tool.call");
    let approval = find("first", "permission.request");
    child(reply, root);
    child(tool, root);
    child(approval, tool);
    assert_eq!(text(root, "gen_ai.operation.name"), "invoke_agent");
    assert_eq!(text(reply, "gen_ai.operation.name"), "chat");
    assert_eq!(text(tool, "gen_ai.operation.name"), "execute_tool");
    assert!(attribute(approval, "gen_ai.operation.name").is_none());
    assert_eq!(text(reply, "gen_ai.request.model"), "chat-model");
    assert_eq!(text(tool, "gen_ai.tool.name"), "shell");
    assert_eq!(text(approval, "codeagent.turn.id"), "turn/1");
    result(tool, "rejected", StatusCode::Unset);
    result(approval, "rejected", StatusCode::Unset);

    for (run, session) in [("left", "worker-a"), ("right", "worker-b")] {
        let agent = find(run, "agent.run");
        assert_eq!(text(agent, "codeagent.session.id"), session);
        child(agent, root);
        child(find(run, "model.reply"), agent);
    }
    result(find("right", "model.reply"), "failed", StatusCode::Error);
    result(find("right", "agent.run"), "failed", StatusCode::Error);
}
