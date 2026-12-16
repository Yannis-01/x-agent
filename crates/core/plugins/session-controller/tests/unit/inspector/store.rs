//! Cache transitions and bounded retention.

use super::{BlockRecord, NetworkStore, RequestSeed};

fn request(store: &NetworkStore, turn: &str) {
    store.begin_request(RequestSeed {
        session_id: "session-1".to_owned(),
        run_id: "run-1".to_owned(),
        turn_id: turn.to_owned(),
        request_id: format!("request-{turn}"),
        query_source: "user".to_owned(),
        provider_id: Some("provider-1".to_owned()),
        model_id: Some("model-1".to_owned()),
        body: br#"{"messages":[{"role":"user","content":"hello"}]}"#.to_vec(),
        truncated: false,
    });
}

fn reply(store: &NetworkStore, turn: &str, message: &str) {
    store.reply_started(
        "session-1",
        "run-1",
        turn,
        message,
        "provider-1",
        "model-1",
        "stream",
    );
}

#[test]
fn lifecycle_keeps_request_chunks_blocks_and_outcome() {
    let store = NetworkStore::with_capacity(4);
    request(&store, "turn-1");
    reply(&store, "turn-1", "message-1");
    store.chunk(
        "session-1",
        "run-1",
        "turn-1",
        "message-1",
        "part_0",
        "Thinking",
        "想",
    );
    store.chunk(
        "session-1",
        "run-1",
        "turn-1",
        "message-1",
        "part_1",
        "Text",
        "答",
    );
    store.block(
        store.records().front_mut().expect("record exists"),
        BlockRecord {
            part_id: "part_2".to_owned(),
            kind: "tool".to_owned(),
            text: None,
            signature: None,
            call_id: Some("call-1".to_owned()),
            tool: Some("read".to_owned()),
            input: Some(serde_json::json!({"path": "a.txt"})),
            started_at_ms: 1,
            ended_at_ms: Some(2),
        },
    );
    store.completed(
        "session-1",
        "run-1",
        "turn-1",
        "message-1",
        "completed",
        None,
    );

    let (total, summaries) = store.summaries("", 10);
    assert_eq!(total, 1);
    assert_eq!(summaries[0].state, "completed");
    let detail = store.detail(summaries[0].id).expect("detail exists");
    let pretty = &detail["pretty"];
    assert_eq!(pretty["reasoning"], "想");
    assert_eq!(pretty["content"], "答");
    assert_eq!(pretty["toolCalls"][0]["name"], "read");
    assert!(
        detail["record"]["requestBody"]
            .as_str()
            .is_some_and(|body| body.contains("hello"))
    );
}

#[test]
fn capacity_evicts_the_oldest_record() {
    let store = NetworkStore::with_capacity(2);
    request(&store, "turn-1");
    request(&store, "turn-2");
    request(&store, "turn-3");
    let (total, summaries) = store.summaries("", 10);
    assert_eq!(total, 2);
    assert_eq!(summaries[0].turn_id, "turn-3");
    assert_eq!(summaries[1].turn_id, "turn-2");
}

#[test]
fn search_matches_request_and_streamed_content() {
    let store = NetworkStore::with_capacity(2);
    request(&store, "turn-1");
    reply(&store, "turn-1", "message-1");
    store.chunk(
        "session-1",
        "run-1",
        "turn-1",
        "message-1",
        "part_0",
        "Text",
        "needle",
    );
    assert_eq!(store.summaries("needle", 10).1.len(), 1);
    assert_eq!(store.summaries("missing", 10).1.len(), 0);
}
