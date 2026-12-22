//! Exercise Cordis delivery, deactivation, and the actual OTLP/HTTP payload.
#[path = "plugin/recovery.rs"]
mod recovery;
#[path = "plugin/settings.rs"]
mod settings;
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

async fn receive_body(stream: TcpStream) -> (String, Vec<u8>) {
    read_request(stream, Some("Basic cGs6c2s="), None).await
}

async fn read_request(
    stream: TcpStream,
    authorization: Option<&str>,
    api_key: Option<&str>,
) -> (String, Vec<u8>) {
    respond(stream, authorization, api_key, None).await
}

async fn respond(
    stream: TcpStream,
    authorization: Option<&str>,
    api_key: Option<&str>,
    fail: Option<&str>,
) -> (String, Vec<u8>) {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).await.unwrap();
    let signal = line
        .strip_prefix("POST /tenant/collector/v1/")
        .unwrap()
        .strip_suffix(" HTTP/1.1\r\n")
        .unwrap()
        .to_owned();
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
    assert_eq!(
        headers.get("authorization").map(String::as_str),
        authorization
    );
    assert_eq!(headers.get("x-api-key").map(String::as_str), api_key);
    assert_eq!(headers["content-type"], "application/x-protobuf");
    let mut body = vec![0; headers["content-length"].parse().unwrap()];
    reader.read_exact(&mut body).await.unwrap();
    // Message and approval keys include PRIVATE. Check the raw request, not just decoded tags.
    for secret in [PRIVATE, "call+7", "call|7"] {
        assert!(!body.windows(secret.len()).any(|s| s == secret.as_bytes()));
        assert!(headers.values().all(|value| !value.contains(secret)));
    }
    if fail == Some(signal.as_str()) {
        reader.get_mut().write_all(
            b"HTTP/1.1 503 Service Unavailable\r\nRetry-After: 5\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        ).await.unwrap();
    } else {
        reader.get_mut().write_all(
        b"HTTP/1.1 200 OK\r\nContent-Type: application/x-protobuf\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    ).await.unwrap();
    }
    (signal, body)
}

async fn receive(stream: TcpStream) -> Vec<Span> {
    let (path, body) = receive_body(stream).await;
    assert_eq!(path, "traces");
    let request = ExportTraceServiceRequest::decode(body.as_slice()).unwrap();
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
    mount_with_signals(false).await
}

async fn mount_with_signals(all: bool) -> (Runtime, Activation, TcpListener) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (host, activation) = mount_at(listener.local_addr().unwrap(), all, None).await;
    (host, activation, listener)
}

async fn mount_at(
    addr: std::net::SocketAddr,
    all: bool,
    dir: Option<&std::path::Path>,
) -> (Runtime, Activation) {
    let endpoint = format!("http://{addr}/tenant/collector/v1/traces");
    let config = Config::from_lookup(|key| match key {
        "CODEAGENT_OTEL_ENABLED" => Some("true".into()),
        "CODEAGENT_OTEL_TRACES_ENDPOINT" => Some(endpoint.clone()),
        "CODEAGENT_OTEL_METRICS_ENDPOINT" if all => Some(endpoint.replace("/traces", "/metrics")),
        "CODEAGENT_OTEL_LOGS_ENDPOINT" if all => Some(endpoint.replace("/traces", "/logs")),
        "CODEAGENT_OTEL_HEADERS" => Some(r#"{"Authorization":"Basic cGs6c2s="}"#.into()),
        _ => None,
    })
    .unwrap()
    .unwrap();
    let config = match dir {
        Some(dir) => config.with_storage_dir(dir.to_owned()).unwrap(),
        None => config,
    };
    let host = Runtime::new(tokio::runtime::Handle::current());
    let ctx = host.context();
    let activation = Factory
        .activate(&ctx, OtelTelemetryPlugin, config)
        .await
        .unwrap();

    (host, activation)
}

#[tokio::test]
async fn three_authenticated_exports_match_the_same_root_on_shutdown() {
    use opentelemetry_proto::tonic::collector::{
        logs::v1::ExportLogsServiceRequest, metrics::v1::ExportMetricsServiceRequest,
    };
    use opentelemetry_proto::tonic::metrics::v1::metric::Data;
    let (host, activation, listener) = mount_with_signals(true).await;
    Run::untagged(&host.context(), "signal-session", "signal-run").end(LoopOutcome::Completed);
    let server = async {
        let mut bodies = std::collections::HashMap::new();
        for _ in 0..3 {
            let (stream, _) = listener.accept().await.unwrap();
            let (path, body) = receive_body(stream).await;
            assert!(bodies.insert(path, body).is_none());
        }
        bodies
    };
    let (result, bodies) = tokio::time::timeout(Duration::from_secs(6), async {
        tokio::join!(activation.deactivate(), server)
    })
    .await
    .unwrap();
    result.unwrap();
    let root = ExportTraceServiceRequest::decode(bodies["traces"].as_slice()).unwrap();
    let span = &root.resource_spans[0].scope_spans[0].spans[0];
    assert_eq!(span.name, "agent.run");
    let logs = ExportLogsServiceRequest::decode(bodies["logs"].as_slice()).unwrap();
    let log = &logs.resource_logs[0].scope_logs[0].log_records[0];
    let metrics = ExportMetricsServiceRequest::decode(bodies["metrics"].as_slice()).unwrap();
    let Some(Data::Histogram(h)) = &metrics.resource_metrics[0].scope_metrics[0].metrics[0].data
    else {
        panic!()
    };
    let sample = &h.data_points[0].exemplars[0];
    assert_eq!(sample.trace_id, span.trace_id);
    assert_eq!(sample.span_id, span.span_id);
    assert_eq!(log.trace_id, span.trace_id);
    assert_eq!(log.span_id, span.span_id);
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
async fn exports_genai_content_on_the_corresponding_otlp_spans() {
    let (host, activation, listener) = mount().await;
    let ctx = host.context();
    let run = Run::prompted(&ctx, "chat", "first", "问题 \"A\"\n第二行");
    run.start_reply(1);
    run.reply_text(1, &format!("答复 🦀 password={PRIVATE}"));
    run.finish_reply(1, LlmReplyOutcome::Completed);
    run.rejected_tool("call|7");
    run.end(LoopOutcome::Completed);

    let spans = drain(activation, listener).await;
    for span in &spans {
        assert_eq!(text(span, "gen_ai.conversation.id"), "chat");
        assert!(
            !span
                .attributes
                .iter()
                .any(|a| a.key.starts_with("langfuse."))
        );
    }
    let root = by_run(&spans, "first", "agent.run");
    let reply = by_run(&spans, "first", "model.reply");
    let tool = by_run(&spans, "first", "tool.call");
    let json =
        |span: &Span, key| serde_json::from_str::<serde_json::Value>(text(span, key)).unwrap();
    assert_eq!(
        json(root, "gen_ai.input.messages"),
        serde_json::json!([{
            "role": "user", "parts": [{"type": "text", "content": "问题 \"A\"\n第二行"}]
        }])
    );
    for span in [root, reply] {
        assert_eq!(
            json(span, "gen_ai.output.messages"),
            serde_json::json!([{
                "role": "assistant", "finish_reason": "unknown",
                "parts": [{"type": "text", "content": "答复 🦀 [REDACTED]"}]
            }])
        );
    }
    count(root, "gen_ai.usage.input_tokens", 13);
    count(root, "gen_ai.usage.output_tokens", 7);
    assert!(attribute(reply, "gen_ai.usage.input_tokens").is_none());
    assert_eq!(
        json(tool, "gen_ai.tool.call.arguments"),
        serde_json::json!({"password": "[REDACTED]"})
    );
    assert!(attribute(tool, "gen_ai.tool.call.result").is_none());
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
