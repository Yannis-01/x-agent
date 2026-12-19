//! Projection of model inputs before provider encoding. Runs on the writer thread.
use core_contracts::{
    CacheTtl, MediaType, ModelUsage,
    structured_model::{
        AdapterCall, CacheControl, Chunk, ContentBlock, ImageSource, MessageContent,
        ReasoningDelta, Role,
    },
};
use model_access_contracts::inference::{CallControls, ThinkingConfig};
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc};

pub(crate) struct Snapshot {
    pub decision: Option<crate::reasoning_policy::Decision>,
    pub model: String,
    pub call: Arc<AdapterCall>,
    pub controls: CallControls,
}

fn omit_nulls(mut value: Value) -> Value {
    if let Some(map) = value.as_object_mut() {
        map.retain(|_, v| !v.is_null());
    }
    value
}
impl Snapshot {
    pub fn params(&self) -> Value {
        let call = &self.call;
        let meta = &call.metadata;
        let controls = &self.controls;
        let mut params = omit_nulls(json!({
            "model": self.model,
            "max_tokens": controls.max_output_tokens_override,
            "temperature": controls.temperature,
            "top_p": controls.top_p,
            "stop": controls.stop,
            "thinking": controls.thinking,
            "enable_thinking": controls.thinking.map(|v| v != ThinkingConfig::Disabled),
            "tool_choice": controls.tool_choice,
            "transport": controls.transport,
            "enable_prompt_caching": controls.enable_prompt_caching,
            "skip_cache_write": controls.skip_cache_write,
            "speed": controls.speed,
            "task_budget": call.task_budget.map(|v| json!({"total": v.total, "remaining": v.remaining}))
        }));
        params["output_config"] = omit_nulls(json!({
            "effort": controls.effort_value, "format": controls.output_format
        }));
        if let Some(decision) = &self.decision {
            params["agent_effort"] = decision.json();
        }
        params["metadata"] = omit_nulls(json!({
            "query_source": meta.query_source, "trace_id": meta.trace_id,
            "session_id": meta.session_id,
            "agent_id": meta.agent_id, "agent_type": meta.agent_type,
            "input_token_count": meta.input_token_count
        }));
        params["messages"] = call
            .messages
            .iter()
            .map(|message| {
                let role = match message.role {
                    Role::User => "user",
                    Role::Assistant => "assistant",
                    _ => "unknown",
                };
                let mut value = json!({"role": role});
                value["content"] = content(&message.content);
                value
            })
            .collect();
        params["system"] = call.system.iter().map(|block| {
            omit_nulls(json!({
                "type": "text", "text": block.text, "cache_control": cache(block.cache_control.as_ref())
            }))
        }).collect();
        params["tools"] = call.tools.iter().map(|tool| {
            omit_nulls(json!({
                "name": tool.name, "description": tool.description, "input_schema": tool.input_schema,
                "cache_control": cache(tool.cache_control.as_ref()), "allowed_callers": tool.allowed_callers,
                "defer_loading": tool.defer_loading, "eager_input_streaming": tool.eager_input_streaming,
                "strict": tool.strict
            }))
        }).collect();
        params
    }
}

fn cache(control: Option<&CacheControl>) -> Option<Value> {
    let ttl = match &control?.ttl {
        CacheTtl::FiveMinutes => "5m",
        CacheTtl::OneHour => "1h",
        CacheTtl::Other(v) => v,
        _ => "unknown",
    };
    Some(json!({"type":"ephemeral","ttl":ttl}))
}

fn content(message: &MessageContent) -> Value {
    match message {
        MessageContent::Text(text) => json!(text),
        MessageContent::Blocks(items) => Value::Array(items.iter().map(block).collect()),
    }
}

fn block(item: &ContentBlock) -> Value {
    match item {
        ContentBlock::Text {
            text,
            citations,
            cache_control,
        } => omit_nulls(
            json!({"type":"text","text":text,"citations":citations,"cache_control":cache(cache_control.as_ref())}),
        ),
        ContentBlock::Image {
            source,
            cache_control,
        } => {
            let source = match source {
                ImageSource::Base64 { data, media_type } => {
                    let mime = match media_type {
                        MediaType::Png => "image/png",
                        MediaType::Jpeg => "image/jpeg",
                        MediaType::Other(v) => v,
                        _ => "unknown",
                    };
                    json!({"type":"base64","data":data,"media_type":mime})
                }
                ImageSource::Url { url } => json!({"type":"url","url":url}),
                _ => Value::Null,
            };
            omit_nulls(
                json!({"type":"image","source":source,"cache_control":cache(cache_control.as_ref())}),
            )
        }
        ContentBlock::Thinking {
            thinking,
            signature,
        } => omit_nulls(json!({"type":"thinking","thinking":thinking,"signature":signature})),
        ContentBlock::RedactedThinking { data } => json!({"type":"redacted_thinking","data":data}),
        ContentBlock::ToolUse {
            id,
            name,
            input,
            caller,
            cache_control,
        } => {
            let mut value = omit_nulls(
                json!({"type":"tool_use","id":id,"name":name,"caller":caller,"cache_control":cache(cache_control.as_ref())}),
            );
            value["input"] = input.clone();
            value
        }
        ContentBlock::ToolResult {
            tool_use_id,
            content: result,
            is_error,
            cache_control,
        } => omit_nulls(json!({
            "type":"tool_result","tool_use_id":tool_use_id,"content":result.as_ref().map(content),
            "is_error":is_error,"cache_control":cache(cache_control.as_ref())
        })),
        ContentBlock::Extension {
            block_type,
            payload,
        } => json!({"type":block_type,"payload":payload}),
        _ => json!({"type":"unknown"}),
    }
}

#[derive(Default)]
pub(crate) struct Partial {
    pub usage: Option<ModelUsage>,
    blocks: BTreeMap<u32, Part>,
}
#[derive(Default)]
struct Part {
    text: String,
    thinking: String,
    id: Option<String>,
    name: Option<String>,
    arguments: String,
    completed: Option<ContentBlock>,
}

impl Partial {
    pub fn record(&mut self, chunk: &Chunk) {
        match chunk {
            Chunk::TextDelta { block_index, text } => self
                .blocks
                .entry(*block_index)
                .or_default()
                .text
                .push_str(text),
            Chunk::ReasoningDelta {
                block_index,
                delta: ReasoningDelta::Thinking { text, .. },
            } => self
                .blocks
                .entry(*block_index)
                .or_default()
                .thinking
                .push_str(text),
            Chunk::ToolCallDelta { block_index, delta } => {
                let part = self.blocks.entry(*block_index).or_default();
                if delta.id.is_some() {
                    part.id.clone_from(&delta.id);
                }
                if delta.name.is_some() {
                    part.name.clone_from(&delta.name);
                }
                part.arguments.push_str(&delta.partial_json);
            }
            Chunk::BlockCompleted { block_index, block } => {
                self.blocks.insert(
                    *block_index,
                    Part {
                        completed: Some(block.clone()),
                        ..Default::default()
                    },
                );
            }
            Chunk::Usage(usage) => self.usage = Some(*usage),
            _ => {}
        }
    }
    pub fn fill(self, row: &mut Value) {
        let usage = self.usage.unwrap_or_default();
        row["usage"] = json!({"input_tokens":usage.input_tokens,"output_tokens":usage.output_tokens,
            "cache_read_input_tokens":usage.cached_input_tokens,"cost_micros":usage.cost_micros});
        row["partialContent"] = Value::Array(self.blocks.into_values().map(Part::value).collect());
    }
}

impl Part {
    fn value(self) -> Value {
        if let Some(item) = self.completed {
            block(&item)
        } else if !self.thinking.is_empty() {
            json!({"type": "thinking", "thinking": self.thinking})
        } else if self.id.is_some() || self.name.is_some() || !self.arguments.is_empty() {
            json!({"type": "tool_use", "id": self.id, "name": self.name, "partial_json": self.arguments})
        } else {
            json!({"type": "text", "text": self.text})
        }
    }
}
