//! Render the model request projection as a stable JSON document.

use agent_runtime_contracts::services::execution_and_scheduling::events as ev;
use core_contracts::structured_model::{
    AdapterMessage, ContentBlock, ImageSource, MessageContent, Role, SystemBlock, ToolSchema,
};
use serde_json::{Value, json};

pub(crate) fn body(request: &ev::LoopLlmRequestView) -> Value {
    json!({
        "requestId": request.request_id.as_str(),
        "querySource": request.query_source,
        "model": request.model.as_ref().map(|model| json!({
            "providerId": model.provider_id,
            "modelId": model.model_id,
        })),
        "systemPrompt": request.system_prompt.iter().map(system_block).collect::<Vec<_>>(),
        "messages": request.messages.iter().map(message).collect::<Vec<_>>(),
        "tools": request.tools.iter().map(tool).collect::<Vec<_>>(),
        "options": {
            "maxOutputTokens": request.options.max_output_tokens,
        },
    })
}

fn system_block(block: &SystemBlock) -> Value {
    json!({
        "text": block.text,
        "cacheControl": block.cache_control.is_some(),
    })
}

fn message(message: &AdapterMessage) -> Value {
    json!({
        "role": role(message.role),
        "content": content_json(&message.content),
    })
}

fn role(role: Role) -> &'static str {
    match role {
        Role::User => "user",
        Role::Assistant => "assistant",
        _ => "unknown",
    }
}

fn content_json(content: &MessageContent) -> Value {
    match content {
        MessageContent::Text(text) => json!({ "type": "text", "text": text }),
        MessageContent::Blocks(blocks) => json!({
            "type": "blocks",
            "blocks": blocks.iter().map(block).collect::<Vec<_>>(),
        }),
    }
}

fn block(block: &ContentBlock) -> Value {
    match block {
        ContentBlock::Text { text, .. } => json!({ "type": "text", "text": text }),
        ContentBlock::Image { source, .. } => json!({
            "type": "image",
            "source": image_source(source),
        }),
        ContentBlock::Thinking {
            thinking,
            signature,
        } => json!({
            "type": "thinking",
            "thinking": thinking,
            "signature": signature,
        }),
        ContentBlock::RedactedThinking { data } => json!({
            "type": "redacted_thinking",
            "data": data,
        }),
        ContentBlock::ToolUse {
            id, name, input, ..
        } => json!({
            "type": "tool_use",
            "id": id,
            "name": name,
            "input": input,
        }),
        ContentBlock::ToolResult {
            tool_use_id,
            content,
            is_error,
            ..
        } => json!({
            "type": "tool_result",
            "toolUseId": tool_use_id,
            "content": content.as_ref().map(content_json),
            "isError": is_error,
        }),
        ContentBlock::Extension {
            block_type,
            payload,
        } => json!({
            "type": "extension",
            "blockType": block_type,
            "payload": payload,
        }),
        _ => json!({ "type": "unsupported" }),
    }
}

fn image_source(source: &ImageSource) -> Value {
    match source {
        ImageSource::Base64 { data, media_type } => json!({
            "type": "base64",
            "data": data,
            "mediaType": format!("{media_type:?}"),
        }),
        ImageSource::Url { url } => json!({ "type": "url", "url": url }),
        _ => json!({ "type": "unsupported" }),
    }
}

fn tool(tool: &ToolSchema) -> Value {
    json!({
        "name": tool.name,
        "description": tool.description,
        "inputSchema": tool.input_schema,
        "strict": tool.strict,
        "deferLoading": tool.defer_loading,
        "eagerInputStreaming": tool.eager_input_streaming,
        "allowedCallers": tool.allowed_callers,
    })
}
