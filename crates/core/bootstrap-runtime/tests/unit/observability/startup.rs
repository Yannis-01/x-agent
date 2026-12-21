use super::{Startup, TARGET};
use crate::observability::context_log::ContextJson;
use serde_json::Value;
use std::{
    io,
    sync::{Arc, Mutex},
};

#[derive(Clone, Default)]
struct Buffer(Arc<Mutex<Vec<u8>>>);

impl io::Write for Buffer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().write(bytes)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

const PARENT: &str = "00-11111111111111111111111111111111-2222222222222222-01";

fn capture(run: impl FnOnce()) -> Vec<Value> {
    let buffer = Buffer::default();
    let writer = buffer.clone();
    let subscriber = tracing_subscriber::fmt()
        .json()
        .event_format(ContextJson)
        .with_writer(move || writer.clone())
        .finish();
    tracing::subscriber::with_default(subscriber, run);
    let bytes = buffer.0.lock().unwrap();
    std::str::from_utf8(&bytes)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap()["fields"].take())
        .collect()
}

#[test]
fn startup_scopes_bootstrap_and_releases_context_before_serving() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let events = capture(|| {
        let startup = Startup::begin(Some(PARENT), Some("vendor=value"), false);
        runtime
            .block_on(startup.open(async {
                tokio::task::yield_now().await;
                tracing::info!(target: TARGET, count = 7, "opening");
                Ok::<_, ()>(())
            }))
            .unwrap();
        startup.ready(|| tracing::info!(target: TARGET, "ready"));
        tracing::info!(target: TARGET, "serving");
    });
    let [root, starting, child, opening, opened, ready, end, serving] = events.as_slice() else {
        panic!("unexpected startup events: {events:?}");
    };
    assert_eq!(root["trace_id"], "11111111111111111111111111111111");
    assert_eq!(root["parent_span_id"], "2222222222222222");
    assert_eq!(root["span_kind"], "Internal");
    assert_eq!(starting["span_id"], root["span_id"]);
    assert_eq!(child["parent_span_id"], root["span_id"]);
    assert_eq!(opening["trace_id"], root["trace_id"]);
    assert_eq!(opening["span_id"], child["span_id"]);
    assert_eq!(opening["count"], 7);
    assert_eq!(opened["outcome"], "completed");
    assert_eq!(ready["span_id"], root["span_id"]);
    assert_eq!(end["outcome"], "completed");
    assert!(end["duration_ms"].is_number());
    assert!(serving.get("trace_id").is_none());
}

#[test]
fn invalid_process_parent_stays_private_and_open_failure_closes_both_spans() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let events = capture(|| {
        let startup = Startup::begin(Some("sensitive-invalid-header"), None, false);
        let result = runtime.block_on(startup.open(async { Err::<(), _>("private-error") }));
        assert!(result.is_err());
    });
    let text = serde_json::to_string(&events).unwrap();
    assert!(!text.contains("sensitive-invalid-header"));
    assert!(!text.contains("private-error"));
    assert!(events[0].get("parent_span_id").is_none());
    assert_eq!(events[0]["trace_id"].as_str().unwrap().len(), 32);
    let failures = events
        .iter()
        .filter(|e| e["outcome"] == "failed")
        .collect::<Vec<_>>();
    assert_eq!(failures.len(), 2);
    assert_eq!(failures[0]["parent_span_id"], failures[1]["span_id"]);
}

#[test]
fn ordinary_logs_keep_explicit_identity_and_only_inherit_the_current_journey() {
    let events = capture(|| {
        let ctx = agent_observation::Context::root("core", "fixture")
            .with_journey("abcdabcdabcdabcdabcdabcdabcdabcd");
        ctx.in_scope(|| {
            tracing::info!(target: TARGET, "normal");
            tracing::info!(target: TARGET, trace_id = "explicit", "foreign");
            tracing::info!(target: TARGET, journey_id = "other", "different journey");
        });
    });
    assert_eq!(events[0]["journey_id"], "abcdabcdabcdabcdabcdabcdabcdabcd");
    assert_eq!(events[1]["trace_id"], "explicit");
    assert!(events[1].get("span_id").is_none());
    assert!(events[2].get("trace_id").is_none());
}
