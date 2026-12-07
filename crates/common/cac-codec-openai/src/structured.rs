use crate::{ChatResponse, EmbeddedError, PATH, Usage};
use core_contracts::{ErrorCategory, ModelFailure, ModelFailureDetail};
use futures_util::StreamExt;
use model_access_contracts::inference::{
    AdapterCall, AdapterChunkStream, CallFailure, Chunk, ContentBlock, DecodeContext,
    EncodeContext, EncodedRequest, FrameStream, MessageContent, ModelReply, ReasoningDelta, Role,
    StopReason, ToolCallDelta, TransportPreference,
};
use model_inference_support::{
    MAX_REQUEST_BYTES, embedded_failure, json_post, missing_body, protocol_failure,
    tools::WireCall, wire_frames,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};

#[cfg(test)]
#[path = "../tests/unit/protocol/structured.rs"]
mod tests;

pub(super) fn has_custom_tools(call: &AdapterCall) -> bool {
    call.tools.iter().any(|tool| {
        !tool_execution_contracts::services::TEXT_OPERATIONS
            .iter()
            .any(|operation| {
                tool_execution_contracts::services::text_tool_name(*operation) == tool.name
            })
    })
}

pub(super) fn encode(
    call: &AdapterCall,
    context: &EncodeContext,
) -> Result<EncodedRequest, CallFailure> {
    let mut messages: Vec<Value> = call
        .system
        .iter()
        .map(|system| json!({"role": "system", "content": system.text}))
        .collect();
    let mut pending = HashSet::new();
    for message in &call.messages {
        let role = match message.role {
            Role::User => "user",
            Role::Assistant => "assistant",
            _ => return Err(ErrorCategory::Validation.into()),
        };
        let mut text = String::new();
        let mut tools = Vec::new();
        let mut results = Vec::new();
        match &message.content {
            MessageContent::Text(value) => text.push_str(value),
            MessageContent::Blocks(blocks) => {
                for block in blocks {
                    match block {
                        ContentBlock::Text { text: value, .. } => text.push_str(value),
                        ContentBlock::Thinking { .. } | ContentBlock::RedactedThinking { .. } => {}
                        ContentBlock::ToolUse {
                            id, name, input, ..
                        } if message.role == Role::Assistant => {
                            tools.push((
                                id,
                                json!({"id": id, "type": "function",
                                "function": {"name": name, "arguments": input.to_string()}}),
                            ));
                        }
                        ContentBlock::ToolResult {
                            tool_use_id,
                            content,
                            ..
                        } if message.role == Role::User => {
                            let result = match content {
                                Some(MessageContent::Text(value)) => value.as_str(),
                                None => "",
                                _ => return Err(ErrorCategory::Validation.into()),
                            };
                            if !pending.remove(tool_use_id) {
                                return Err(ErrorCategory::Validation.into());
                            }
                            results.push(json!({"role": "tool", "tool_call_id": tool_use_id, "content": result}));
                        }
                        _ => return Err(ErrorCategory::Validation.into()),
                    }
                }
            }
        }
        if !pending.is_empty() && (!text.is_empty() || !tools.is_empty() || results.is_empty()) {
            return Err(ErrorCategory::Validation.into());
        }
        messages.extend(results);
        if !tools.is_empty() {
            let mut calls = Vec::with_capacity(tools.len());
            for (id, tool) in tools {
                if !pending.insert(id.clone()) {
                    return Err(ErrorCategory::Validation.into());
                }
                calls.push(tool);
            }
            messages.push(json!({"role": role, "content": text, "tool_calls": calls}));
        } else if !text.is_empty() {
            messages.push(json!({"role": role, "content": text}));
        }
    }
    if !pending.is_empty() || messages.is_empty() {
        return Err(ErrorCategory::Validation.into());
    }
    let tools: Vec<_> = call
        .tools
        .iter()
        .map(|tool| {
            let mut function = json!({"name": tool.name, "parameters": tool.input_schema});
            if let Some(description) = &tool.description {
                function["description"] = json!(description);
            }
            if let Some(strict) = tool.strict {
                function["strict"] = json!(strict);
            }
            json!({"type": "function", "function": function})
        })
        .collect();
    let streaming = !matches!(
        context.controls.transport,
        Some(TransportPreference::NonStream)
    );
    let mut body =
        json!({"model": context.model, "messages": messages, "tools": tools, "stream": streaming});
    if streaming {
        body["stream_options"] = json!({"include_usage": true});
    }
    if let Some(limit) = context
        .max_output_tokens
        .or(context.controls.max_output_tokens_override)
    {
        let field = if context.controls.max_output_tokens_override.is_some() {
            "max_completion_tokens"
        } else {
            "max_tokens"
        };
        body[field] = json!(limit);
    }
    if let Some(value) = context.controls.temperature {
        body["temperature"] = json!(value);
    }
    if let Some(value) = context.controls.top_p {
        body["top_p"] = json!(value);
    }
    if let Some(stop) = context
        .controls
        .stop
        .as_ref()
        .filter(|stop| !stop.is_empty())
    {
        body["stop"] = json!(stop);
    }
    if let Some(thinking) = &context.controls.thinking {
        use model_access_contracts::inference::ThinkingConfig;
        let kind = if *thinking == ThinkingConfig::Disabled {
            "disabled"
        } else {
            "enabled"
        };
        body["thinking"] = json!({"type": kind});
    }
    if let Some(effort) = &context.controls.effort_value {
        body["reasoning_effort"] = json!(effort.0);
    }
    let bytes = serde_json::to_vec(&body).map_err(|_| ErrorCategory::Internal)?;
    if bytes.len() > MAX_REQUEST_BYTES {
        return Err(ErrorCategory::ResourceExhausted.into());
    }
    Ok(json_post(PATH, bytes.into(), streaming))
}

pub(super) fn decode(frames: FrameStream, context: &DecodeContext) -> AdapterChunkStream {
    if context.streaming {
        return decode_stream(frames, context);
    }
    let header = context.header.clone();
    Box::pin(async_stream::stream! {
        let mut source = wire_frames(frames);
        let result = match source.next().await {
            Some(Ok(frame)) => decode_reply(&frame.data),
            Some(Err(error)) => Err(error),
            None => Err(missing_body()),
        };
        if let Ok(reply) = &result {
            yield Ok(Chunk::BlockStart(header));
            for (index, block) in reply.content.iter().enumerate() {
                yield Ok(Chunk::BlockCompleted { block_index: index as u32, block: block.clone() });
            }
        }
        yield Ok(Chunk::Finish(result.map_err(CallFailure::from)));
    })
}

fn decode_reply(body: &[u8]) -> Result<ModelReply, core_contracts::ModelFailure> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Outcome {
        Failure { error: EmbeddedError },
        Success(ChatResponse),
    }
    let invalid = || protocol_failure(ErrorCategory::Validation);
    let ChatResponse {
        choices: [choice],
        usage,
    } = match serde_json::from_slice(body).map_err(|_| invalid())? {
        Outcome::Failure { error } => return Err(embedded_failure(error.code.as_deref())),
        Outcome::Success(response) => response,
    };
    finish_reply(choice.message, choice.finish_reason, usage)
}

fn finish_reply(
    message: crate::ReplyMessage,
    finish_reason: String,
    usage: Usage,
) -> Result<ModelReply, ModelFailure> {
    let invalid = || protocol_failure(ErrorCategory::Validation);
    if message.role != "assistant" || message.function_call.is_some() {
        return Err(invalid());
    }
    let calls = message.tool_calls.unwrap_or_default();
    let mut content = Vec::new();
    let finish = match finish_reason.as_str() {
        "stop" if calls.is_empty() && message.content.is_some() => StopReason::EndTurn,
        "tool_calls" if !calls.is_empty() => StopReason::ToolUse,
        reason @ ("length" | "content_filter") => {
            let category = if reason == "length" {
                ErrorCategory::ResourceExhausted
            } else {
                ErrorCategory::PermissionDenied
            };
            return Err(
                core_contracts::ModelFailure::from(category).with_usage(usage.receipt().ok())
            );
        }
        _ => return Err(invalid()),
    };
    if let Some(text) = message.content {
        content.push(ContentBlock::Text {
            text,
            citations: None,
            cache_control: None,
        });
    }
    let mut ids = HashSet::new();
    for call in calls {
        let (id, name, input) = call.into_structured().map_err(protocol_failure)?;
        if !ids.insert(id.clone()) {
            return Err(invalid());
        }
        content.push(ContentBlock::ToolUse {
            id,
            name,
            input,
            caller: None,
            cache_control: None,
        });
    }
    Ok(ModelReply {
        message_id: None,
        content,
        usage: usage.receipt().map_err(protocol_failure)?,
        finish,
    })
}

#[derive(Deserialize)]
struct StreamFrame {
    id: Option<String>,
    model: Option<String>,
    #[serde(default)]
    choices: Vec<StreamChoice>,
    usage: Option<Usage>,
    error: Option<EmbeddedError>,
}

#[derive(Deserialize)]
struct StreamChoice {
    index: u32,
    delta: StreamDelta,
    finish_reason: Option<String>,
}

#[derive(Deserialize)]
struct StreamDelta {
    role: Option<String>,
    content: Option<String>,
    #[serde(alias = "reasoning")]
    reasoning_content: Option<String>,
    #[serde(default)]
    tool_calls: Option<Vec<StreamTool>>,
    function_call: Option<serde::de::IgnoredAny>,
}

#[derive(Deserialize)]
struct StreamTool {
    index: u32,
    id: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    function: Option<StreamFunction>,
}

#[derive(Default, Deserialize)]
struct StreamFunction {
    name: Option<String>,
    arguments: Option<String>,
}

#[derive(Default)]
struct ToolFragments {
    id: String,
    name: String,
    arguments: String,
    kind: String,
}

#[derive(Default)]
struct ReplyFragments {
    text: Option<String>,
    reasoning: String,
    tools: BTreeMap<u32, ToolFragments>,
    finish_reason: Option<String>,
    usage: Option<Usage>,
}

const TEXT_INDEX: u32 = 0;
const REASONING_INDEX: u32 = 1;
const FIRST_TOOL_INDEX: u32 = 2;
const MAX_STREAM_BYTES: usize = 16 * 1024 * 1024;

fn decode_stream(frames: FrameStream, context: &DecodeContext) -> AdapterChunkStream {
    let mut header = context.header.clone();
    let signal = context.signal.clone();
    Box::pin(async_stream::stream! {
        let mut source = wire_frames(frames);
        let mut fragments = ReplyFragments::default();
        let mut started = false;
        let mut bytes = 0usize;
        let result = loop {
            if signal.is_cancelled() {
                break Err(ErrorCategory::Cancelled.into());
            }
            let item = source.next().await;
            let frame = match item {
                Some(Ok(frame)) => frame,
                Some(Err(error)) => break Err(error),
                None => break Err(truncated()),
            };
            bytes = bytes.saturating_add(frame.data.len());
            if bytes > MAX_STREAM_BYTES {
                break Err(ErrorCategory::ResourceExhausted.into());
            }
            if frame.data.as_slice() == b"[DONE]" {
                break fragments.finish();
            }
            let frame: StreamFrame = match serde_json::from_slice(&frame.data) {
                Ok(frame) => frame,
                Err(_) => break Err(protocol_failure(ErrorCategory::Validation)),
            };
            if let Some(error) = frame.error {
                break Err(embedded_failure(error.code.as_deref()));
            }
            if !started {
                started = true;
                header.model_request_id = frame.id;
                if let Some(model) = frame.model {
                    header.resolved_model_id = model;
                }
                yield Ok(Chunk::BlockStart(header.clone()));
            }
            match fragments.accept(frame.choices, frame.usage) {
                Ok(chunks) => {
                    for chunk in chunks {
                        yield Ok(chunk);
                    }
                }
                Err(error) => break Err(protocol_failure(error)),
            }
        };
        if let Ok((reply, indices)) = &result {
            for (block_index, block) in indices.iter().zip(&reply.content) {
                yield Ok(Chunk::BlockCompleted { block_index: *block_index, block: block.clone() });
            }
            yield Ok(Chunk::Usage(reply.usage.clone()));
        }
        yield Ok(Chunk::Finish(result.map(|(reply, _)| reply).map_err(CallFailure::from)));
    })
}

fn truncated() -> ModelFailure {
    ModelFailure::from_detail(ModelFailureDetail::Truncated)
}

impl ReplyFragments {
    fn accept(
        &mut self,
        mut choices: Vec<StreamChoice>,
        usage: Option<Usage>,
    ) -> Result<Vec<Chunk>, ErrorCategory> {
        if usage.is_some() {
            self.usage = usage;
        }
        let mut chunks = Vec::new();
        if choices.is_empty() {
            return Ok(chunks);
        }
        if choices.len() != 1 || choices[0].index != 0 || self.finish_reason.is_some() {
            return Err(ErrorCategory::Validation);
        }
        let choice = choices.pop().expect("one choice");
        let delta = choice.delta;
        if delta
            .role
            .as_deref()
            .is_some_and(|role| role != "assistant")
            || delta.function_call.is_some()
        {
            return Err(ErrorCategory::Validation);
        }
        self.finish_reason = choice.finish_reason;
        if let Some(text) = delta.content {
            self.text.get_or_insert_with(String::new).push_str(&text);
            if !text.is_empty() {
                chunks.push(Chunk::TextDelta {
                    block_index: TEXT_INDEX,
                    text,
                });
            }
        }
        if let Some(text) = delta.reasoning_content.filter(|text| !text.is_empty()) {
            self.reasoning.push_str(&text);
            chunks.push(Chunk::ReasoningDelta {
                block_index: REASONING_INDEX,
                delta: ReasoningDelta::Thinking {
                    text,
                    signature: None,
                },
            });
        }
        for tool in delta.tool_calls.into_iter().flatten() {
            let block_index = tool
                .index
                .checked_add(FIRST_TOOL_INDEX)
                .ok_or(ErrorCategory::Validation)?;
            let state = self.tools.entry(tool.index).or_default();
            if let Some(kind) = tool.kind {
                if kind != "function" {
                    return Err(ErrorCategory::Validation);
                }
                state.kind = kind;
            }
            let function = tool.function.unwrap_or_default();
            let partial_json = function.arguments.unwrap_or_default();
            if let Some(id) = &tool.id {
                state.id.push_str(id);
            }
            if let Some(name) = &function.name {
                state.name.push_str(name);
            }
            state.arguments.push_str(&partial_json);
            chunks.push(Chunk::ToolCallDelta {
                block_index,
                delta: ToolCallDelta {
                    id: tool.id,
                    name: function.name,
                    partial_json,
                },
            });
        }
        Ok(chunks)
    }

    fn finish(self) -> Result<(ModelReply, Vec<u32>), ModelFailure> {
        let mut indices = Vec::new();
        if self.text.is_some() {
            indices.push(TEXT_INDEX);
        }
        let reasoning_index = indices.len();
        if !self.reasoning.is_empty() {
            indices.push(REASONING_INDEX);
        }
        let calls = self
            .tools
            .into_iter()
            .map(|(index, tool)| {
                indices.push(index + FIRST_TOOL_INDEX);
                WireCall::from_fragments(tool.id, tool.kind, tool.name, tool.arguments)
            })
            .collect();
        let mut reply = finish_reply(
            crate::ReplyMessage {
                role: "assistant".into(),
                content: self.text,
                tool_calls: Some(calls),
                function_call: None,
            },
            self.finish_reason.ok_or_else(truncated)?,
            self.usage.ok_or_else(truncated)?,
        )?;
        if !self.reasoning.is_empty() {
            reply.content.insert(
                reasoning_index,
                ContentBlock::Thinking {
                    thinking: self.reasoning,
                    signature: None,
                },
            );
        }
        Ok((reply, indices))
    }
}
