use super::*;
use agent_observation::{Context, in_turn};
use std::{
    io,
    sync::{Arc, Mutex},
};

struct Log(Arc<Mutex<Vec<u8>>>);

impl io::Write for Log {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn attempts_keep_the_turn_parent_and_close_once_with_bounded_outcomes() {
    let output = Arc::new(Mutex::new(Vec::new()));
    let buffer = output.clone();
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_writer(move || Log(buffer.clone()))
        .finish();
    let turn = Context::root("agent-core", "turn");
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    tracing::subscriber::with_default(subscriber, || {
        let dropped = rt.block_on(in_turn(Some(turn.clone()), async {
            let mut first = ModelHttpAttempt::start(&Method::POST);
            first.headers(429);
            first.finish();

            tokio::task::yield_now().await;
            let mut retry = ModelHttpAttempt::start(&Method::POST);
            retry.headers(200);
            retry.finish();

            let mut interrupted = ModelHttpAttempt::start(&Method::POST);
            interrupted.headers(200);
            interrupted.fail(HttpAttemptStage::Response, ErrorCategory::Timeout);
            let mut dropped = ModelHttpAttempt::start(&Method::POST);
            dropped.headers(200);
            dropped
        }));
        assert!(agent_observation::current_context().is_none());
        drop(dropped);
    });
    let output = output.lock().unwrap();
    let events: Vec<serde_json::Value> = std::str::from_utf8(&output)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(events.len(), 8, "one start and one terminal per attempt");
    for (pair, outcome) in
        events
            .chunks_exact(2)
            .zip(["rejected", "completed", "timed_out", "cancelled"])
    {
        let (start, end) = (&pair[0]["fields"], &pair[1]["fields"]);
        assert_eq!(start["stage"], "started");
        assert_eq!(end["outcome"], outcome);
        assert_eq!(start["span_id"], end["span_id"]);
        assert_eq!(end["parent_span_id"], turn.span_id());
        assert_eq!(end["trace_id"], turn.trace_id());
        assert_eq!(end["http_request_method"], "POST");
        assert!(end.get("http_route").is_none());
    }
    assert_eq!(events[1]["fields"]["http_response_status_code"], 429);
    assert_eq!(events[5]["fields"]["error_type"], "model_timeout");
    assert_ne!(
        events[0]["fields"]["span_id"],
        events[2]["fields"]["span_id"]
    );
}
