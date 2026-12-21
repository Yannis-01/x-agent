//! Responses function calls keep their own items and pair by call_id, not position.
use agent_model_inference_support::{
    CONTEXT_ATTACHMENT_BLOCK, WireModelControls, context_attachment_text, json_post,
};
use core_contracts::ErrorCategory;
use model_access_contracts::inference::{
    AdapterCall, ContentBlock, EncodeContext, EncodedRequest, MessageContent, Role, ThinkingConfig,
    ToolSchema, TransportPreference,
};
use serde_json::{Value, json};
use std::collections::HashSet;

pub(super) fn tools(schemas: &[ToolSchema], strict: bool) -> Vec<Value> {
    schemas
        .iter()
        .map(|tool| {
            let mut item = json!({
                "type": "function",
                "name": tool.name,
                "parameters": tool.input_schema,
                "strict": tool.strict.unwrap_or(strict),
            });
            if let Some(description) = &tool.description {
                item["description"] = json!(description);
            }
            item
        })
        .collect()
}

fn tool_output(content: Option<&MessageContent>) -> Result<String, ErrorCategory> {
    match content {
        None => Ok(String::new()),
        Some(MessageContent::Text(text)) => Ok(text.clone()),
        Some(MessageContent::Blocks(blocks)) => blocks
            .iter()
            .map(|block| match block {
                ContentBlock::Text { text, .. } => Ok(text.as_str()),
                _ => Err(ErrorCategory::Validation),
            })
            .collect(),
    }
}

pub(super) fn encode(
    call: &AdapterCall,
    ctx: &EncodeContext,
) -> Result<EncodedRequest, ErrorCategory> {
    let controls = &ctx.controls;
    let limit = ctx
        .max_output_tokens
        .or(controls.max_output_tokens_override);
    if limit == Some(0) {
        return Err(ErrorCategory::ResourceExhausted);
    }
    let mut input = Vec::new();
    let mut pending = HashSet::new();
    let mut seen = HashSet::new();
    for message in &call.messages {
        let role = match message.role {
            Role::User => "user",
            Role::Assistant => "assistant",
            _ => return Err(ErrorCategory::Validation),
        };
        let mut items = Vec::new();
        let mut calls = Vec::new();
        let mut results = Vec::new();
        match &message.content {
            MessageContent::Text(text) => items.push(json!({"role":role,"content":text})),
            MessageContent::Blocks(blocks) => {
                for block in blocks {
                    match block {
                        ContentBlock::Text { text, .. } => {
                            if !text.is_empty() {
                                items.push(json!({"role":role,"content":text}));
                            }
                        }
                        ContentBlock::Extension {
                            block_type,
                            payload,
                        } if block_type == CONTEXT_ATTACHMENT_BLOCK => {
                            if let Some(text) = context_attachment_text(payload) {
                                items.push(json!({"role":role,"content":text}));
                            }
                        }
                        ContentBlock::Thinking { .. }
                        | ContentBlock::RedactedThinking { .. }
                        | ContentBlock::Extension { .. } => {}
                        ContentBlock::ToolUse {
                            id, name, input, ..
                        } if message.role == Role::Assistant => {
                            if id.is_empty()
                                || name.is_empty()
                                || !input.is_object()
                                || !seen.insert(id)
                            {
                                return Err(ErrorCategory::Validation);
                            }
                            calls.push(id);
                            items.push(json!({"type":"function_call","call_id":id,"name":name,"arguments":input.to_string()}));
                        }
                        ContentBlock::ToolResult {
                            tool_use_id,
                            content,
                            ..
                        } if message.role == Role::User => {
                            if !pending.remove(tool_use_id) {
                                return Err(ErrorCategory::Validation);
                            }
                            results.push(json!({"type":"function_call_output","call_id":tool_use_id,"output":tool_output(content.as_ref())?}));
                        }
                        _ => return Err(ErrorCategory::Validation),
                    }
                }
            }
        }
        if !pending.is_empty() && !items.is_empty() {
            return Err(ErrorCategory::Validation);
        }
        pending.extend(calls);
        input.extend(results);
        input.extend(items);
    }
    if !pending.is_empty() || input.is_empty() {
        return Err(ErrorCategory::Validation);
    }
    let streaming = controls.transport != Some(TransportPreference::NonStream);
    let body = super::payload(
        &ctx.model,
        input,
        call.system.iter().map(|s| s.text.as_str()).collect(),
        tools(&call.tools, false),
        super::OutputOptions {
            parallel: true,
            request_controls: Some((call, controls)),
        },
        streaming,
        WireModelControls {
            temperature: controls.temperature,
            top_p: controls.top_p,
            output_tokens: limit.map(u64::from),
            enable_thinking: controls
                .thinking
                .as_ref()
                .map(|v| *v != ThinkingConfig::Disabled),
            reasoning_effort: controls.effort_value.as_ref().map(|v| v.0.clone()),
            ..Default::default()
        },
    )?;
    Ok(json_post(super::PATH, body, streaming))
}
