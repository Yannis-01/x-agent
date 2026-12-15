//! Pretty assembly from chunks and complete blocks.

use super::assemble;
use crate::inspector::capture::{BlockRecord, ChunkRecord};
use serde_json::json;

fn chunk(part_id: &str, field: &str, text: &str) -> ChunkRecord {
    ChunkRecord {
        part_id: part_id.to_owned(),
        field: field.to_owned(),
        chunk: text.to_owned(),
        at_ms: 0,
    }
}

fn block(part_id: &str, kind: &str, text: Option<&str>) -> BlockRecord {
    BlockRecord {
        part_id: part_id.to_owned(),
        kind: kind.to_owned(),
        text: text.map(str::to_owned),
        signature: None,
        call_id: None,
        tool: None,
        input: None,
        started_at_ms: 0,
        ended_at_ms: None,
    }
}

#[test]
fn complete_blocks_beat_chunks_and_keep_tool_input() {
    let chunks = vec![chunk("part_0", "Text", "ignored")];
    let mut tool = block("part_1", "tool", None);
    tool.call_id = Some("call-1".to_owned());
    tool.tool = Some("read".to_owned());
    tool.input = Some(json!({"path": "a.txt"}));
    let blocks = vec![
        block("part_0", "reasoning", Some("先想一想")),
        block("part_2", "text", Some("答案")),
        tool,
    ];
    let pretty = assemble(&chunks, &blocks).expect("blocks produce a pretty view");
    assert_eq!(pretty.protocol, "agent-runtime/llm-blocks");
    assert_eq!(pretty.reasoning, "先想一想");
    assert_eq!(pretty.content, "答案");
    assert_eq!(pretty.tool_calls.len(), 1);
    assert_eq!(pretty.tool_calls[0].id, "call-1");
    assert_eq!(pretty.tool_calls[0].name, "read");
}

#[test]
fn chunks_are_concatenated_by_field_and_tool_input_is_parsed() {
    let chunks = vec![
        chunk("part_0", "Thinking", "思考"),
        chunk("part_0", "Thinking", "一下"),
        chunk("part_1", "Text", "正文"),
        chunk("part_2", "ToolInput", "{\"path\":"),
        chunk("part_2", "ToolInput", "\"a.txt\"}"),
    ];
    let pretty = assemble(&chunks, &[]).expect("chunks produce a pretty view");
    assert_eq!(pretty.protocol, "agent-runtime/llm-chunks");
    assert_eq!(pretty.reasoning, "思考一下");
    assert_eq!(pretty.content, "正文");
    assert_eq!(pretty.tool_calls.len(), 1);
    assert_eq!(pretty.tool_calls[0].arguments, json!({"path": "a.txt"}));
}

#[test]
fn empty_interaction_has_no_pretty_view() {
    assert!(assemble(&[], &[]).is_none());
}
