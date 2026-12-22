//! No tracing subscriber is installed in this process. Only explicit business
//! events may reach our exporter, both in memory and via the persistent store.
#[allow(dead_code)]
mod support;

use agent_runtime_contracts::{
    execution_and_scheduling::LoopOutcome,
    services::execution_and_scheduling::events::LlmReplyOutcome,
};
use agent_telemetry::{Scope, event};
use codeagent_plugin_otel_telemetry::{Config, Factory, OtelTelemetryPlugin};
use cordis_plugin_sdk::Runtime;
use opentelemetry_proto::tonic::collector::{
    logs::v1::ExportLogsServiceRequest, trace::v1::ExportTraceServiceRequest,
};
use prost::Message;
use std::time::Duration;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
};

#[tokio::test]
async fn independent_events_match_real_ids_and_stop_on_unload() {
    const REPLY: &str = "synthetic-trace-only-reply";
    for mode in ["disabled", "memory", "persistent"] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/v1", listener.local_addr().unwrap());
        let directory = tempfile::tempdir().unwrap();
        let config = Config::from_lookup(|key| match key {
            "CODEAGENT_OTEL_ENABLED" => Some("true".into()),
            "CODEAGENT_OTEL_TRACES_ENDPOINT" => Some(format!("{base}/traces")),
            "CODEAGENT_OTEL_LOGS_ENDPOINT" if mode != "disabled" => Some(format!("{base}/logs")),
            _ => None,
        })
        .unwrap()
        .unwrap()
        .with_business_logs();
        let config = if mode == "persistent" {
            config
                .with_storage_dir(directory.path().join("storage"))
                .unwrap()
        } else {
            config
        };
        let host = Runtime::new(tokio::runtime::Handle::current());
        let ctx = host.context();
        let active = Factory
            .activate(&ctx, OtelTelemetryPlugin, config)
            .await
            .unwrap();
        assert_eq!(agent_telemetry::receiver().is_some(), mode != "disabled");
        if mode == "disabled" {
            active.deactivate().await.unwrap();
            continue;
        }
        let run = support::Run::untagged(&ctx, "chat", "run");
        run.before_model("turn/1");
        run.start_reply(1);
        run.reply_text(1, REPLY);
        tracing::error!(body = support::PRIVATE, "legacy_record_only");
        Scope::run("chat", "run")
            .turn("turn/1")
            .model()
            .during(async {
                tokio::spawn(Scope::current().during(async {
                    event!(Warn, "transport_retry", retry_number = 1, stream_chunks = 9);
                }))
                .await
                .unwrap();
            })
            .await;
        run.finish_reply(1, LlmReplyOutcome::Completed);
        run.after_model("turn/1", None);
        run.end(LoopOutcome::Completed);

        let mut logs = Vec::new();
        let mut spans = Vec::new();
        let receive = async {
            while spans.len() < 3 || logs.len() < 2 {
                let (socket, _) = listener.accept().await.unwrap();
                let mut reader = BufReader::new(socket);
                let mut line = String::new();
                reader.read_line(&mut line).await.unwrap();
                let path = line.split_whitespace().nth(1).unwrap().to_owned();
                let mut len = None;
                loop {
                    line.clear();
                    reader.read_line(&mut line).await.unwrap();
                    if line == "\r\n" {
                        break;
                    }
                    if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        len = Some(value.trim().parse::<usize>().unwrap());
                    }
                }
                let mut bytes = vec![0; len.unwrap()];
                reader.read_exact(&mut bytes).await.unwrap();
                reader
                    .get_mut()
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    .await
                    .unwrap();
                match path.as_str() {
                    "/v1/traces" => spans.extend(
                        ExportTraceServiceRequest::decode(&*bytes)
                            .unwrap()
                            .resource_spans
                            .remove(0)
                            .scope_spans
                            .remove(0)
                            .spans,
                    ),
                    "/v1/logs" => {
                        for private in [support::PRIVATE, "legacy_record_only", REPLY] {
                            assert!(
                                !bytes
                                    .windows(private.len())
                                    .any(|s| s == private.as_bytes())
                            );
                        }
                        logs.extend(
                            ExportLogsServiceRequest::decode(&*bytes)
                                .unwrap()
                                .resource_logs
                                .remove(0)
                                .scope_logs
                                .remove(0)
                                .log_records,
                        );
                    }
                    _ => panic!("unexpected signal"),
                }
            }
        };
        let (report, ()) = tokio::time::timeout(Duration::from_secs(6), async {
            tokio::join!(active.deactivate(), receive)
        })
        .await
        .unwrap();
        report.unwrap();
        assert!(agent_telemetry::receiver().is_none());
        assert_eq!(spans.len(), 3);
        assert_eq!(logs.len(), 2);
        let reply = spans.iter().find(|s| s.name == "model.reply").unwrap();
        let business = logs
            .iter()
            .find(|r| r.event_name.starts_with("codeagent.business."))
            .unwrap();
        assert_eq!(business.trace_id, reply.trace_id);
        assert_eq!(business.span_id, reply.span_id);
        let conversation = reply
            .attributes
            .iter()
            .find(|a| a.key == "gen_ai.conversation.id")
            .expect("reply span must carry the root conversation ID");
        assert!(business.attributes.contains(conversation));
        assert!(
            reply
                .attributes
                .iter()
                .any(|a| a.key == "gen_ai.output.messages")
        );
        assert_eq!(business.severity_text, "WARN");
        assert!(business.attributes.iter().any(|a| {
            a.key == "codeagent.model.stream_chunks"
                && matches!(
                    a.value.as_ref().and_then(|v| v.value.as_ref()),
                    Some(opentelemetry_proto::tonic::common::v1::any_value::Value::IntValue(9))
                )
        }));
        assert!(
            business
                .attributes
                .iter()
                .any(|a| a.key == "codeagent.model.retry_number")
        );
    }
}
