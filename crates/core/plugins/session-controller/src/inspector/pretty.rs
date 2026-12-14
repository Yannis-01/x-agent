//! Assemble streamed chunks and completed blocks into the pretty view.

use super::capture::{BlockRecord, ChunkRecord};
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PrettyStream {
    pub(crate) protocol: String,
    pub(crate) reasoning: String,
    pub(crate) content: String,
    pub(crate) tool_calls: Vec<PrettyToolCall>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PrettyToolCall {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) arguments: Value,
}

/// Prefer complete blocks; fall back to concatenating chunk deltas.
pub(crate) fn assemble(chunks: &[ChunkRecord], blocks: &[BlockRecord]) -> Option<PrettyStream> {
    if chunks.is_empty() && blocks.is_empty() {
        return None;
    }
    let (chunk_reasoning, chunk_content, chunk_tools) = from_chunks(chunks);
    let mut pretty = PrettyStream {
        protocol: if blocks.is_empty() {
            "agent-runtime/llm-chunks".to_owned()
        } else {
            "agent-runtime/llm-blocks".to_owned()
        },
        reasoning: chunk_reasoning,
        content: chunk_content,
        tool_calls: chunk_tools,
    };
    let mut reasoning_covered = false;
    let mut content_covered = false;
    let mut tools_covered = false;
    for block in blocks {
        match block.kind.as_str() {
            "text" => {
                if let Some(text) = &block.text {
                    if !content_covered {
                        pretty.content.clear();
                        content_covered = true;
                    }
                    pretty.content.push_str(text);
                }
            }
            "reasoning" => {
                if let Some(text) = &block.text {
                    if !reasoning_covered {
                        pretty.reasoning.clear();
                        reasoning_covered = true;
                    }
                    pretty.reasoning.push_str(text);
                }
            }
            "tool" => {
                if !tools_covered {
                    pretty.tool_calls.clear();
                    tools_covered = true;
                }
                pretty.tool_calls.push(PrettyToolCall {
                    id: block.call_id.clone().unwrap_or_default(),
                    name: block.tool.clone().unwrap_or_default(),
                    arguments: block.input.clone().unwrap_or(Value::Null),
                });
            }
            _ => {}
        }
    }
    Some(pretty)
}

fn from_chunks(chunks: &[ChunkRecord]) -> (String, String, Vec<PrettyToolCall>) {
    let mut reasoning = String::new();
    let mut content = String::new();
    let mut tool_inputs: BTreeMap<String, String> = BTreeMap::new();
    for chunk in chunks {
        match chunk.field.as_str() {
            "Thinking" => reasoning.push_str(&chunk.chunk),
            "Text" => content.push_str(&chunk.chunk),
            "ToolInput" => tool_inputs
                .entry(chunk.part_id.clone())
                .or_default()
                .push_str(&chunk.chunk),
            _ => {}
        }
    }
    let tools = tool_inputs
        .into_iter()
        .map(|(part_id, arguments)| PrettyToolCall {
            id: part_id,
            name: String::new(),
            arguments: serde_json::from_str::<Value>(&arguments)
                .unwrap_or_else(|_| Value::String(arguments)),
        })
        .collect();
    (reasoning, content, tools)
}

#[cfg(test)]
#[path = "../../tests/unit/inspector/pretty.rs"]
mod tests;
