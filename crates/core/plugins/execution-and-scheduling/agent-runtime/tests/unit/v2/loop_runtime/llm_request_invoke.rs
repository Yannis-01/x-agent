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
    let ordered = content_blocks(stream);
    assert!(calls.missing(&ordered, &reply).unwrap().is_empty());
    reply.insert(0, call("new-1", 1));
    reply.push(call("new-2", 2));
    let ids: Vec<_> = calls
        .missing(&ordered, &reply)
        .unwrap()
        .into_iter()
        .filter_map(|block| match block {
            ContentBlock::ToolUse { id, .. } => Some(id.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(ids, ["new-1", "new-2"]);
    assert!(calls.record(&call("2", 77)).is_err());
    assert!(calls.record(&call("terminal-only", 2)).unwrap());
}

#[test]
fn finish_preserves_mixed_terminal_text_and_tools_without_replaying_streamed_calls() {
    let text = ContentBlock::Text {
        text: "same".into(),
        citations: None,
        cache_control: None,
    };
    let mut calls = ToolCalls::default();
    let stream = [text.clone(), call("old", 1)];
    for block in &stream {
        assert!(calls.record(block).unwrap());
    }
    let reply = [
        text.clone(),
        text,
        call("new", 2),
        call("old", 1),
        call("new", 2),
    ];
    let delta = calls.missing(&stream, &reply).unwrap();
    assert_eq!(delta.len(), 2);
    assert!(matches!(delta[0], ContentBlock::Text { .. }));
    assert!(matches!(delta[1],ContentBlock::ToolUse{id,..} if id=="new"));
    let all = ToolCalls::default().missing(&[], &reply).unwrap();
    assert_eq!(all.len(), 4);
    assert!(matches!(all[0], ContentBlock::Text { .. }));
    assert!(matches!(all[1], ContentBlock::Text { .. }));
    assert!(calls.missing(&stream, &[call("old", 88)]).is_err());
}
