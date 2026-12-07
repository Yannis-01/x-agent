use crate::{
    ChatResponse, PATH, Usage, parse_reply, reasoning_text,
    streaming::{Choice, UsageMode, parse_frame, record_usage},
};
use core_contracts::{CancellationToken, ErrorCategory, ModelFailure, ModelFailureDetail};
use futures_util::StreamExt;
use model_access_contracts::inference::{
    AdapterCall, AdapterChunkStream, BlockHeader, CallFailure, Chunk, ContentBlock, DecodeContext,
    EncodeContext, EncodedRequest, FrameStream, MessageContent, ModelReply, ReasoningDelta, Role,
    StopReason, ToolCallDelta, TransportPreference,
};
use model_inference_support::{
    MAX_REQUEST_BYTES, json_post, missing_body, protocol_failure, tools::WireCall, wire_frames,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};

#[cfg(test)]
#[path = "../tests/unit/protocol/structured.rs"]
mod tests;

pub(super) fn encode(
    call: &AdapterCall,
    context: &EncodeContext,
) -> Result<EncodedRequest, CallFailure> {
    if context
        .max_output_tokens
        .or(context.controls.max_output_tokens_override)
        == Some(0)
    {
        return Err(ErrorCategory::ResourceExhausted.into());
    }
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
        let mut text = None;
        let mut tools = Vec::new();
        let mut results = Vec::new();
        match &message.content {
            MessageContent::Text(value) => text = Some(value.clone()),
            MessageContent::Blocks(blocks) => {
                for block in blocks {
                    match block {
                        ContentBlock::Text { text: value, .. } => {
                            if !value.is_empty() {
                                text.get_or_insert_with(String::new).push_str(value);
                            }
                        }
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
        if !pending.is_empty()
            && (text.as_ref().is_some_and(|text| !text.is_empty())
                || !tools.is_empty()
                || results.is_empty())
        {
            return Err(ErrorCategory::Validation.into());
        }
        let has_results = !results.is_empty();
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
        } else if let Some(text) = text.filter(|text| !has_results || !text.is_empty()) {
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
    let mut body = json!({"model": context.model, "messages": messages, "stream": streaming});
    if !tools.is_empty() {
        body["tools"] = json!(tools);
    }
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

pub(super) fn decode(
    frames: FrameStream,
    context: &DecodeContext,
    usage_mode: UsageMode,
) -> AdapterChunkStream {
    if context.streaming {
        return decode_stream(
            frames,
            context.header.clone(),
            context.signal.clone(),
            usage_mode,
        );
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
    let ChatResponse {
        choices: [choice],
        usage,
    } = parse_reply(body)?;
    let message = choice.message;
    finish_reply(
        message.content,
        reasoning_text(message.reasoning_content, message.reasoning),
        message.tool_calls.unwrap_or_default(),
        &choice.finish_reason,
        Some(usage),
    )
}

/// Validate the final tool arguments and assemble the reply for either HTTP format.
fn finish_reply(
    text: Option<String>,
    reasoning: Option<String>,
    calls: Vec<WireCall>,
    finish_reason: &str,
    usage: Option<Usage>,
) -> Result<ModelReply, ModelFailure> {
    let invalid = || protocol_failure(ErrorCategory::Validation);
    let mut content = Vec::new();
    let finish = match finish_reason {
        "stop" if calls.is_empty() && text.is_some() => StopReason::EndTurn,
        "tool_calls" if !calls.is_empty() => StopReason::ToolUse,
        reason @ ("length" | "content_filter") => {
            let category = if reason == "length" {
                ErrorCategory::ResourceExhausted
            } else {
                ErrorCategory::PermissionDenied
            };
            return Err(ModelFailure::from(category)
                .with_usage(usage.as_ref().and_then(|usage| usage.receipt().ok())));
        }
        _ => return Err(invalid()),
    };
    let usage = usage
        .ok_or_else(truncated)?
        .receipt()
        .map_err(protocol_failure)?;
    if let Some(text) = text {
        content.push(ContentBlock::Text {
            text,
            citations: None,
            cache_control: None,
        });
    }
    if let Some(thinking) = reasoning {
        content.push(ContentBlock::Thinking {
            thinking,
            signature: None,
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
        usage,
        finish,
    })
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
    text_index: Option<u32>,
    reasoning_index: Option<u32>,
    finish_reason: Option<String>,
    usage: Option<Usage>,
}

// Reserve the first two indices for text and reasoning.
const FIRST_TOOL_INDEX: u32 = 2;
const MAX_STREAM_BYTES: usize = 16 * 1024 * 1024;

/// Forward the current frame's deltas and wait for DONE before publishing completed blocks.
fn decode_stream(
    frames: FrameStream,
    mut header: BlockHeader,
    signal: CancellationToken,
    usage_mode: UsageMode,
) -> AdapterChunkStream {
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
                Some(Err(error)) => break Err(fragments.preserve_usage(error)),
                None => break Err(fragments.preserve_usage(truncated())),
            };
            bytes = bytes.saturating_add(frame.data.len());
            if bytes > MAX_STREAM_BYTES {
                break Err(ErrorCategory::ResourceExhausted.into());
            }
            let frame = match parse_frame(frame) {
                Ok(Some(frame)) => frame,
                Ok(None) => break fragments.finish(),
                Err(error) => break Err(error),
            };
            if !started {
                started = true;
                header.model_request_id = frame.id;
                if let Some(model) = frame.model {
                    header.resolved_model_id = model;
                }
                yield Ok(Chunk::BlockStart(header.clone()));
            }
            match fragments.accept(frame.choices, frame.usage, usage_mode) {
                Ok(chunks) => {
                    for chunk in chunks {
                        yield Ok(chunk);
                    }
                }
                // Protocol validation may have rejected a conflicting usage receipt.
                Err(error) => break Err(protocol_failure(error)),
            }
        };
        if let Ok((reply, indices)) = &result {
            for (&block_index, block) in indices.iter().zip(&reply.content) {
                yield Ok(Chunk::BlockCompleted { block_index, block: block.clone() });
            }
            yield Ok(Chunk::Usage(reply.usage));
        }
        yield Ok(Chunk::Finish(result.map(|(reply, _)| reply).map_err(CallFailure::from)));
    })
}

fn truncated() -> ModelFailure {
    ModelFailure::from_detail(ModelFailureDetail::Truncated)
}

impl ReplyFragments {
    fn preserve_usage(&self, error: ModelFailure) -> ModelFailure {
        if error.usage.is_some() {
            error
        } else {
            error.with_usage(self.usage.as_ref().and_then(|usage| usage.receipt().ok()))
        }
    }

    /// Accumulate response state while returning only deltas from this frame.
    fn accept(
        &mut self,
        mut choices: Vec<Choice>,
        usage: Option<Usage>,
        usage_mode: UsageMode,
    ) -> Result<Vec<Chunk>, ErrorCategory> {
        let mut chunks = Vec::new();
        if choices.is_empty() {
            record_usage(
                &mut self.usage,
                usage,
                self.finish_reason.is_some(),
                usage_mode,
            )?;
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
        if choice.finish_reason.as_deref().is_some_and(|reason| {
            !matches!(reason, "stop" | "tool_calls" | "length" | "content_filter")
        }) {
            return Err(ErrorCategory::Validation);
        }
        self.finish_reason = choice.finish_reason;
        record_usage(
            &mut self.usage,
            usage,
            self.finish_reason.is_some(),
            usage_mode,
        )?;
        if matches!(
            self.finish_reason.as_deref(),
            Some("length" | "content_filter")
        ) {
            return Ok(chunks);
        }
        // Process reasoning first when both fields occur in the same frame.
        if let Some(text) = reasoning_text(delta.reasoning_content, delta.reasoning) {
            self.reasoning.push_str(&text);
            chunks.push(Chunk::ReasoningDelta {
                block_index: *self
                    .reasoning_index
                    .get_or_insert(u32::from(self.text_index.is_some())),
                delta: ReasoningDelta::Thinking {
                    text,
                    signature: None,
                },
            });
        }
        if let Some(text) = delta.content {
            self.text.get_or_insert_with(String::new).push_str(&text);
            if !text.is_empty() {
                chunks.push(Chunk::TextDelta {
                    block_index: *self
                        .text_index
                        .get_or_insert(u32::from(self.reasoning_index.is_some())),
                    text,
                });
            }
        }
        for tool in delta.tool_calls.into_iter().flatten() {
            let block_index = tool
                .index
                .checked_add(FIRST_TOOL_INDEX)
                .ok_or(ErrorCategory::Validation)?;
            let state = self.tools.entry(block_index).or_default();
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
        let text_index = self.text.as_ref().map(|_| {
            self.text_index
                .unwrap_or(u32::from(self.reasoning_index.is_some()))
        });
        let mut indices: Vec<_> = [text_index, self.reasoning_index]
            .into_iter()
            .flatten()
            .collect();
        let calls = self
            .tools
            .into_iter()
            .map(|(index, tool)| {
                indices.push(index);
                WireCall::from_fragments(tool.id, tool.kind, tool.name, tool.arguments)
            })
            .collect();
        let mut reply = finish_reply(
            self.text,
            Some(self.reasoning).filter(|text| !text.is_empty()),
            calls,
            self.finish_reason.as_deref().ok_or_else(truncated)?,
            self.usage,
        )?;
        // The shared assembler emits text before reasoning, then tools in provider order.
        if matches!((text_index, self.reasoning_index), (Some(text), Some(reasoning)) if reasoning < text)
        {
            indices.swap(0, 1);
            reply.content.swap(0, 1);
        }
        Ok((reply, indices))
    }
}
