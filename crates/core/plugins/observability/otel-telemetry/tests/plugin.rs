//! Exercise Cordis delivery, deactivation, and the actual OTLP/HTTP payload.
mod support;

use agent_runtime_contracts::{
    execution_and_scheduling::LoopOutcome,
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
    assert!(!body.windows(PRIVATE.len()).any(|s| s == PRIVATE.as_bytes()));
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

fn error(span: &Span, outcome: &str) {
    assert_eq!(text(span, "codeagent.outcome"), outcome);
    assert_eq!(span.status.as_ref().unwrap().code(), StatusCode::Error);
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
    first.start_reply();
    first.finish_reply(LlmReplyOutcome::Completed);
    other.rejected_tool();
    first.end(LoopOutcome::Completed);
    Run::untagged(&ctx, "chat", "three").end(LoopOutcome::Completed);
    other.end(LoopOutcome::Completed);
    let spans = drain(activation, listener).await;
    assert_eq!(spans.len(), 6);
    let mut traces = HashSet::new();
    for (run, session) in [("one", "chat"), ("two", "worker"), ("three", "chat")] {
        let find = |name: &str| {
            spans
                .iter()
                .find(|s| s.name == name && text(s, "codeagent.run.id") == run)
                .unwrap()
        };
        let root = find("agent.run");
        assert!(root.parent_span_id.is_empty());
        assert!(traces.insert(&root.trace_id));
        assert_eq!(text(root, "session.id"), session);
        if run == "one" {
            child(find("model.reply"), root);
        } else if run == "two" {
            child(find("tool.call"), root);
            child(find("permission.request"), find("tool.call"));
        }
    }
}

#[tokio::test]
async fn unloading_exports_two_runs_and_preserves_parallel_child_traces() {
    let (host, activation, listener) = mount().await;
    let ctx = host.context();
    let first = Run::start(&ctx, "chat", "first", None);
    first.start_reply();
    first.finish_reply(LlmReplyOutcome::Completed);
    first.rejected_tool();
    let left = Run::start(&ctx, "worker-a", "left", Some("chat"));
    let right = Run::start(&ctx, "worker-b", "right", Some("chat"));
    // Both children use the same turn/message identifiers. The second child outlives its parent.
    left.start_reply();
    right.start_reply();
    left.finish_reply(LlmReplyOutcome::Completed);
    left.end(LoopOutcome::Completed);
    first.end(LoopOutcome::Completed);
    let second = Run::start(&ctx, "chat", "second", None);
    right.finish_reply(LlmReplyOutcome::Failed {
        error: PRIVATE.into(),
    });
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
    let find = |run: &str, name: &str| {
        spans
            .iter()
            .find(|s| s.name == name && text(s, "codeagent.run.id") == run)
            .unwrap_or_else(|| panic!("missing {run} {name}"))
    };
    let root = find("first", "agent.run");
    let next = find("second", "agent.run");
    assert!(root.parent_span_id.is_empty() && next.parent_span_id.is_empty());
    assert_ne!(root.trace_id, next.trace_id);
    assert_eq!(
        attribute(root, "codeagent.run.prompt_tokens"),
        Some(&Value::IntValue(13))
    );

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
    error(tool, "rejected");
    error(approval, "rejected");

    for (run, session) in [("left", "worker-a"), ("right", "worker-b")] {
        let agent = find(run, "agent.run");
        assert_eq!(text(agent, "codeagent.session.id"), session);
        child(agent, root);
        child(find(run, "model.reply"), agent);
    }
    error(find("right", "model.reply"), "failed");
    error(find("right", "agent.run"), "failed");
}
