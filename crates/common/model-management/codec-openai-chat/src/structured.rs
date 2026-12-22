use crate::{
    ChatResponse, ChatThinking, PATH, Usage, parse_reply,
    reasoning::Tags,
    streaming::{ReplyFragments, SseEvent, UsageMode, read_sse},
};
use agent_model_inference_support::observation::Truncation;
use agent_model_inference_support::openai::OpenAiApi;
use agent_model_inference_support::{
    CONTEXT_ATTACHMENT_BLOCK, context_attachment_text, json_post, missing_body, protocol_failure,
    tools::WireCall, wire_frames,
};
use core_contracts::{CancellationToken, ErrorCategory, ModelFailure};
use futures_util::StreamExt;
use model_access_contracts::inference::{
    AdapterCall, AdapterChunkStream, BlockHeader, CallFailure, Chunk, ContentBlock, DecodeContext,
    EncodeContext, EncodedRequest, FrameStream, MessageContent, ModelReply, Role, StopReason,
    TransportPreference,
};
use serde_json::{Value, json};
use std::collections::HashSet;

#[cfg(test)]
#[path = "../tests/unit/protocol/structured.rs"]
mod tests;

pub(super) fn encode(
    call: &AdapterCall,
    context: &EncodeContext,
    thinking: ChatThinking<'_>,
) -> Result<EncodedRequest, CallFailure> {
    encode_with_history(call, context, thinking, |_| false)
}

pub(super) fn encode_with_history(
    call: &AdapterCall,
    context: &EncodeContext,
    thinking: ChatThinking<'_>,
    verified: impl Fn(&str) -> bool,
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
        let mut history = String::new();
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
                        ContentBlock::Extension {
                            block_type,
                            payload,
                        } if block_type == CONTEXT_ATTACHMENT_BLOCK => {
                            if let Some(value) = context_attachment_text(payload) {
                                text.get_or_insert_with(String::new).push_str(value);
                            }
                        }
                        ContentBlock::Thinking {
                            thinking,
                            signature: None,
                        } if message.role == Role::Assistant
                            && !call.tools.is_empty()
                            && !thinking.is_empty()
                            && verified(thinking) =>
                        {
                            history.push_str(thinking);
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
        if text.is_none() && tools.is_empty() && results.is_empty() {
            continue;
        }
        if !pending.is_empty()
            && (text.as_ref().is_some_and(|text| !text.is_empty())
                || !tools.is_empty()
                || results.is_empty())
        {
            return Err(ErrorCategory::Validation.into());
        }
        if message.role == Role::Assistant
            && let Some((thinking, visible)) = text
                .as_deref()
                .and_then(agent_model_inference_support::reasoning_history::leading_think)
        {
            if history.is_empty()
                && !call.tools.is_empty()
                && !thinking.is_empty()
                && verified(thinking)
            {
                history.push_str(thinking);
            }
            text = Some(visible.to_owned());
        }
        let has_results = !results.is_empty();
        messages.extend(results);
        let mut message = if !tools.is_empty() {
            let mut calls = Vec::with_capacity(tools.len());
            for (id, tool) in tools {
                if !pending.insert(id.clone()) {
                    return Err(ErrorCategory::Validation.into());
                }
                calls.push(tool);
            }
            json!({"role": role, "content": text, "tool_calls": calls})
        } else if let Some(text) = text.filter(|text| !has_results || !text.is_empty()) {
            json!({"role": role, "content": text})
        } else {
            continue;
        };
        if !history.is_empty() {
            message["reasoning_content"] = history.into();
        }
        messages.push(message);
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
    OpenAiApi::Chat.apply(&mut body, call, &context.controls)?;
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
    let thinking_enabled = match thinking {
        ChatThinking::Unspecified => None,
        ChatThinking::OpenAi(effort) => {
            body["reasoning_effort"] = json!(effort);
            Some(effort != "none")
        }
        ChatThinking::DeepSeek { enabled, effort } => {
            let kind = if enabled { "enabled" } else { "disabled" };
            body["thinking"] = json!({"type": kind});
            if let Some(effort) = effort {
                body["reasoning_effort"] = json!(effort);
            }
            Some(enabled)
        }
        ChatThinking::Qwen(enabled) => {
            body["enable_thinking"] = json!(enabled);
            Some(enabled)
        }
    };
    let bytes = serde_json::to_vec(&body).map_err(|_| ErrorCategory::Internal)?;
    agent_model_inference_support::observation::record_model_request(
        &context.model,
        streaming,
        thinking_enabled,
    );
    Ok(json_post(PATH, bytes.into(), streaming))
}

/// 根据实际传输方式消费 SSE 或完整 JSON，并输出统一的内容块与终态。
pub(super) fn decode(
    frames: FrameStream,
    context: &DecodeContext,
    usage_mode: UsageMode,
    reasoning_tags: bool,
) -> AdapterChunkStream {
    decode_with_tags(
        wire_frames(frames),
        context.header.clone(),
        context.signal.clone(),
        context.streaming,
        usage_mode,
        reasoning_tags,
    )
}

/// Decode frames from a transport that already enforces its own endpoint and deadlines.
pub fn decode_structured_frames(
    source: agent_model_inference_support::WireFrames<'static>,
    header: BlockHeader,
    signal: CancellationToken,
    streaming: bool,
    usage_mode: UsageMode,
) -> AdapterChunkStream {
    decode_with_tags(source, header, signal, streaming, usage_mode, false)
}

fn decode_with_tags(
    mut source: agent_model_inference_support::WireFrames<'static>,
    header: BlockHeader,
    signal: CancellationToken,
    streaming: bool,
    usage_mode: UsageMode,
    reasoning_tags: bool,
) -> AdapterChunkStream {
    if streaming {
        return decode_stream(source, header, signal, usage_mode, reasoning_tags);
    }
    Box::pin(async_stream::stream! {
        let result = match source.next().await {
            Some(Ok(frame)) => decode_reply(&frame.data, reasoning_tags),
            Some(Err(error)) => Err(error),
            None => Err(missing_body()),
        };
        if let Ok((reply, truncated_tool)) = &result {
            yield Ok(Chunk::Start(header));
            if *truncated_tool {
                yield Ok(agent_model_inference_support::tools::truncated_tool_call());
            }
            for (index, block) in reply.content.iter().enumerate() {
                yield Ok(Chunk::BlockCompleted { block_index: index as u32, block: block.clone() });
            }
        }
        yield Ok(Chunk::Finish(result.map(|(reply, _)| reply).map_err(CallFailure::from)));
    })
}

fn decode_reply(body: &[u8], reasoning_tags: bool) -> Result<(ModelReply, bool), ModelFailure> {
    let ChatResponse {
        choices: [choice],
        usage,
    } = parse_reply(body)?;
    let message = choice.message;
    let calls = message.tool_calls.unwrap_or_default();
    let truncated_tool = choice.finish_reason == "length" && !calls.is_empty();
    let parse_tags = reasoning_tags
        && matches!(
            choice.finish_reason.as_str(),
            "stop" | "tool_calls" | "length"
        );
    let (text, tagged) = Tags::new(parse_tags)
        .split(message.content, choice.finish_reason != "length")
        .map_err(protocol_failure)?;
    let reply = finish_reply(
        text,
        message.reasoning.text().or(tagged),
        calls,
        &choice.finish_reason,
        Some(usage),
    )?;
    Ok((reply, truncated_tool))
}

/// Validate the final tool arguments and assemble the reply for either HTTP format.
fn finish_reply(
    text: Option<String>,
    reasoning: Option<String>,
    mut calls: Vec<WireCall>,
    finish_reason: &str,
    usage: Option<Usage>,
) -> Result<ModelReply, ModelFailure> {
    super::record_chat_stop(finish_reason);
    let invalid = || protocol_failure(ErrorCategory::Validation);
    let mut content = Vec::new();
    let finish = match finish_reason {
        "stop" if calls.is_empty() && text.is_some() => StopReason::EndTurn,
        "stop" | "tool_calls" if !calls.is_empty() => StopReason::ToolUse,
        "length" if usage.is_none() => return Err(ErrorCategory::ResourceExhausted.into()),
        "length" => {
            // Chat 没有逐个工具的完成标志。只有 tool_calls 终态才能交付可执行块。
            calls.clear();
            StopReason::MaxTokens
        }
        "content_filter" => {
            return Err(ModelFailure::from(ErrorCategory::PermissionDenied)
                .with_usage(usage.as_ref().and_then(|usage| usage.receipt().ok())));
        }
        _ => return Err(invalid()),
    };
    let usage = usage
        .ok_or_else(|| Truncation::MissingUsage.failure())?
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

/// 随帧转发共享解码器产生的三类增量。终止时释放帧流，再交付完整块、用量和终态。
fn decode_stream(
    frames: agent_model_inference_support::WireFrames<'static>,
    mut header: BlockHeader,
    signal: CancellationToken,
    usage_mode: UsageMode,
    reasoning_tags: bool,
) -> AdapterChunkStream {
    let mut events = read_sse(
        frames,
        usage_mode,
        Some(Tags::new(reasoning_tags)),
        move || {
            if signal.is_cancelled() {
                Err(ErrorCategory::Cancelled)
            } else {
                Ok(())
            }
        },
    );
    Box::pin(async_stream::stream! {
        while let Some(event) = events.next().await {
            let result = match event {
                Ok(SseEvent::Start(start)) => {
                    header.model_request_id = start.message_id;
                    if let Some(model) = start.model_id {
                        header.resolved_model_id = model;
                    }
                    yield Ok(Chunk::Start(header.clone()));
                    continue;
                }
                Ok(SseEvent::Delta(delta)) => {
                    yield Ok(delta);
                    continue;
                }
                Ok(SseEvent::Done(fragments)) => finish_stream(fragments),
                Err(error) => Err(error),
            };
            drop(events);
            if let Ok((reply, indices)) = &result {
                for (&block_index, block) in indices.iter().zip(&reply.content) {
                    yield Ok(Chunk::BlockCompleted { block_index, block: block.clone() });
                }
                yield Ok(Chunk::Usage(reply.usage));
            }
            yield Ok(Chunk::Finish(result.map(|(reply, _)| reply).map_err(CallFailure::from)));
            return;
        }
    })
}

/// 校验累积的内容和用量，并恢复分片使用的块索引顺序，供完成块和聚合回复使用。
fn finish_stream(fragments: ReplyFragments) -> Result<(ModelReply, Vec<u32>), ModelFailure> {
    let text_index = fragments.text.as_ref().map(|_| {
        fragments
            .text_index
            .unwrap_or(u32::from(fragments.reasoning_index.is_some()))
    });
    let mut indices: Vec<_> = [text_index, fragments.reasoning_index]
        .into_iter()
        .flatten()
        .collect();
    let calls = fragments
        .tools
        .into_iter()
        .map(|(index, tool)| {
            indices.push(index);
            tool.into_wire()
        })
        .collect();
    let mut reply = finish_reply(
        fragments.text,
        Some(fragments.reasoning).filter(|text| !text.is_empty()),
        calls,
        fragments
            .finish_reason
            .as_deref()
            .ok_or_else(|| Truncation::MissingFinishReason.failure())?,
        fragments.usage,
    )?;
    // 工具索引位于末尾，长度截断时对应的调用没有完成块。
    indices.truncate(reply.content.len());
    // The shared assembler emits text before reasoning, then tools in provider order.
    if matches!((text_index, fragments.reasoning_index), (Some(text), Some(reasoning)) if reasoning < text)
    {
        indices.swap(0, 1);
        reply.content.swap(0, 1);
    }
    Ok((reply, indices))
}
