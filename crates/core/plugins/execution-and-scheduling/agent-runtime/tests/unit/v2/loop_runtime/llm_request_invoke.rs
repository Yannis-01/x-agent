use super::*;

fn call(id: &str, arg: u32) -> ContentBlock {
    ContentBlock::ToolUse {
        id: id.into(),
        name: "Read".into(),
        input: serde_json::json!({"arg":arg}),
        caller: None,
        cache_control: None,
    }
}

#[test]
fn sparse_stream_positions_and_dense_finish_share_call_identity() {
    let mut calls = ToolCalls::default();
    let mut stream = vec![];
    for index in 2..130 {
        let block = call(&index.to_string(), index);
        assert!(calls.record(&block).unwrap());
        stream.push(ContentSlot { index, block });
    }
    let mut reply = vec![];
    for index in 2..130 {
        let block = call(&index.to_string(), index);
        assert!(!calls.record(&block).unwrap());
        reply.push(block);
    }
    assert_eq!(merge_content(stream, reply).len(), 128);
    assert!(calls.record(&call("2", 77)).is_err());
    assert!(calls.record(&call("terminal-only", 2)).unwrap());
}
