use crate::{ChatResponse, EmbeddedError, PATH};
use core_contracts::ErrorCategory;
use futures_util::StreamExt;
use model_access_contracts::inference::{
    AdapterCall, AdapterChunkStream, CallFailure, Chunk, ContentBlock, DecodeContext,
    EncodeContext, EncodedRequest, FrameStream, MessageContent, ModelReply, Role, StopReason,
};
use model_inference_support::{
    MAX_REQUEST_BYTES, embedded_failure, json_post, missing_body, protocol_failure, wire_frames,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashSet;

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
    let mut body =
        json!({"model": context.model, "messages": messages, "tools": tools, "stream": false});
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
    Ok(json_post(PATH, bytes.into(), false))
}

pub(super) fn decode(frames: FrameStream, context: &DecodeContext) -> AdapterChunkStream {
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
    let message = choice.message;
    if message.role != "assistant" || message.function_call.is_some() {
        return Err(invalid());
    }
    let calls = message.tool_calls.unwrap_or_default();
    let mut content = Vec::new();
    let finish = match choice.finish_reason.as_str() {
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
