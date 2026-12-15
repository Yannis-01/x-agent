//! OpenAI Chat Completions 协议编解码。

use agent_model_inference_support::{
    UpstreamError, WireModelControls, protocol_failure, tools::WireCall,
};
use bytes::Bytes;
use core_contracts::{
    ErrorCategory, KernelMessage, KernelModelRequest, ModelAction, ModelFailure, ModelReply,
    ModelUsage, TextOperation, TextToolFeedback,
};
use serde::{Deserialize, Serialize, de::IgnoredAny};
use tool_execution_contracts::services::TextToolCatalog;

mod codec;
pub mod streaming;
mod structured;
pub use agent_model_inference_support::WireModelControls as ModelControls;
pub use codec::{ChatThinking, OpenAiChatCodec, PATH};
pub use structured::decode_structured_frames;

#[derive(Serialize)]
struct ChatRequest<'a> {
    model: &'a str,
    messages: Vec<ChatMessage<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_completion_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    top_p: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning_effort: Option<String>,
    stream: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    stream_options: Option<StreamOptions>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tools: Vec<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    thinking: Option<Thinking>,
}

#[derive(Serialize)]
struct Thinking {
    #[serde(rename = "type")]
    kind: &'static str,
}

#[derive(Serialize)]
struct StreamOptions {
    include_usage: bool,
}

#[derive(Serialize)]
struct ChatMessage<'a> {
    role: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    content: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_calls: Option<[WireCall; 1]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_call_id: Option<&'a str>,
}

pub struct ChatOptions<'a> {
    pub model: &'a str,
    pub tools: &'a [TextOperation],
    pub streaming: bool,
    pub tool_catalog: &'a TextToolCatalog,
    pub controls: WireModelControls,
}

pub fn encode(
    request: &KernelModelRequest<'_>,
    options: ChatOptions<'_>,
) -> Result<Bytes, ErrorCategory> {
    let ChatOptions {
        model,
        tools: enabled_tools,
        streaming,
        tool_catalog,
        controls,
    } = options;
    if request.remaining_tokens == 0 {
        return Err(ErrorCategory::ResourceExhausted);
    }
    if request.messages.is_empty() {
        return Err(ErrorCategory::Validation);
    }

    let mut messages = Vec::new();
    let mut expected_feedback = None;
    for message in request.messages {
        if let Some(expected) = expected_feedback
            && !matches!(message, KernelMessage::ToolResult { call_id, .. } if call_id == expected)
        {
            return Err(ErrorCategory::Validation);
        }
        let (role, content, tool_calls, tool_call_id) = match message {
            KernelMessage::System(content) => ("system", Some(content.as_str()), None, None),
            KernelMessage::User(content) | KernelMessage::RetrievedContext(content) => {
                ("user", Some(content.as_str()), None, None)
            }
            KernelMessage::Assistant(content) => ("assistant", Some(content.as_str()), None, None),
            KernelMessage::ToolCall(call) if !enabled_tools.is_empty() => {
                expected_feedback = Some(&call.call_id);
                (
                    "assistant",
                    None,
                    Some([WireCall::encode(call, enabled_tools)?]),
                    None,
                )
            }
            KernelMessage::ToolResult { call_id, feedback }
                if expected_feedback.take().is_some() =>
            {
                let text = match feedback {
                    TextToolFeedback::Completed(text) => text.as_str(),
                    TextToolFeedback::Denied => "Tool request denied.",
                };
                ("tool", Some(text), None, Some(call_id.as_str()))
            }
            KernelMessage::ToolCall(_) | KernelMessage::ToolResult { .. } => {
                return Err(ErrorCategory::Validation);
            }
        };
        messages.push(ChatMessage {
            role,
            content,
            tool_calls,
            tool_call_id,
        });
    }
    if expected_feedback.is_some() {
        return Err(ErrorCategory::Validation);
    }

    let output_tokens = controls
        .output_tokens
        .or((request.remaining_tokens != u64::MAX).then_some(request.remaining_tokens));
    let enable_thinking = thinking_enabled(
        controls.enable_thinking,
        controls.reasoning_effort.as_deref(),
    );
    let encoded = serde_json::to_vec(&ChatRequest {
        model,
        messages,
        max_tokens: output_tokens.filter(|_| !controls.modern_chat_budget),
        max_completion_tokens: output_tokens.filter(|_| controls.modern_chat_budget),
        temperature: controls.temperature,
        top_p: controls.top_p,
        reasoning_effort: controls.reasoning_effort,
        stream: streaming,
        stream_options: streaming.then_some(StreamOptions {
            include_usage: true,
        }),
        tools: enabled_tools
            .iter()
            .copied()
            .map(|op| tool_schema(tool_catalog, op))
            .collect(),
        thinking: controls.enable_thinking.map(|enabled| Thinking {
            kind: if enabled { "enabled" } else { "disabled" },
        }),
    })
    .map_err(|_| ErrorCategory::Internal)?;
    agent_model_inference_support::observation::record_model_request(
        model,
        streaming,
        enable_thinking,
    );
    Ok(encoded.into())
}

fn tool_schema(catalog: &TextToolCatalog, operation: TextOperation) -> serde_json::Value {
    let entry = catalog.definition(operation);
    serde_json::json!({
        "type":"function",
        "function": {
            "name": entry.name, "description": entry.description, "strict": true,
            "parameters": catalog.input_schema()
        }
    })
}

fn thinking_enabled(explicit: Option<bool>, effort: Option<&str>) -> Option<bool> {
    explicit.or_else(|| effort.map(|effort| effort != "none"))
}

fn record_chat_stop(reason: &str) {
    let reason = match reason {
        "stop" => "stop",
        "tool_calls" => "tool_calls",
        "length" => "length",
        "content_filter" => "content_filter",
        _ => return,
    };
    agent_model_inference_support::observation::record_model_stop(reason);
}

#[derive(Deserialize)]
struct ChatResponse {
    choices: [Choice; 1],
    usage: Usage,
}

#[derive(Deserialize)]
struct Choice {
    message: ReplyMessage,
    finish_reason: String,
}

#[derive(Deserialize)]
struct ReplyMessage {
    role: String,
    content: Option<String>,
    reasoning_content: Option<serde_json::Value>,
    reasoning: Option<serde_json::Value>,
    #[serde(default)]
    tool_calls: Option<Vec<WireCall>>,
    function_call: Option<IgnoredAny>,
}

#[derive(Deserialize)]
struct Usage {
    prompt_tokens: u64,
    completion_tokens: u64,
    total_tokens: Option<u64>,
    prompt_tokens_details: Option<PromptTokens>,
    /// DeepSeek 系兼容网关把缓存命中放在顶层而不是 `prompt_tokens_details`：
    /// `{"prompt_tokens":91,"prompt_cache_hit_tokens":64,...}`。缺省字段按「没上报」处理。
    prompt_cache_hit_tokens: Option<u64>,
    cache_creation_input_tokens: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct PromptTokens {
    cached_tokens: Option<u64>,
}

/// Providers may attach structured reasoning metadata alongside the text field.
fn reasoning_text(
    content: Option<serde_json::Value>,
    alternative: Option<serde_json::Value>,
) -> Option<String> {
    [content, alternative]
        .into_iter()
        .flatten()
        .find_map(|value| match value {
            serde_json::Value::String(text) if !text.is_empty() => Some(text),
            _ => None,
        })
}

fn parse_reply(body: &[u8]) -> Result<ChatResponse, ModelFailure> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Outcome {
        Failure { error: UpstreamError },
        Success(ChatResponse),
    }
    let response = match serde_json::from_slice(body)
        .map_err(|_| protocol_failure(ErrorCategory::Validation))?
    {
        Outcome::Failure { error } => return Err(error.embedded_failure()),
        Outcome::Success(response) => response,
    };
    let message = &response.choices[0].message;
    if message.role != "assistant" || message.function_call.is_some() {
        return Err(protocol_failure(ErrorCategory::Validation));
    }
    Ok(response)
}

pub fn decode(body: &[u8], enabled_tools: &[TextOperation]) -> Result<ModelReply, ModelFailure> {
    let ChatResponse {
        choices: [choice],
        usage,
    } = parse_reply(body)?;
    let ReplyMessage {
        content,
        tool_calls,
        ..
    } = choice.message;
    finalize(
        &choice.finish_reason,
        content,
        tool_calls,
        usage,
        enabled_tools,
    )
}

fn finalize(
    finish_reason: &str,
    content: Option<String>,
    tool_calls: Option<Vec<WireCall>>,
    usage: Usage,
    enabled_tools: &[TextOperation],
) -> Result<ModelReply, ModelFailure> {
    record_chat_stop(finish_reason);
    let action = match finish_reason {
        "stop" if tool_calls.as_ref().is_none_or(Vec::is_empty) => {
            ModelAction::Final(content.ok_or_else(|| protocol_failure(ErrorCategory::Validation))?)
        }
        "tool_calls" if content.as_deref().is_none_or(str::is_empty) => {
            let [only_call]: [WireCall; 1] = tool_calls
                .ok_or_else(|| protocol_failure(ErrorCategory::Validation))?
                .try_into()
                .map_err(|_| protocol_failure(ErrorCategory::Validation))?;
            ModelAction::TextTool(only_call.decode(enabled_tools).map_err(protocol_failure)?)
        }
        reason @ ("length" | "content_filter") => {
            let category = if reason == "length" {
                ErrorCategory::ResourceExhausted
            } else {
                ErrorCategory::PermissionDenied
            };
            // 保留协议结束原因，只有通过校验的回执才允许恢复已知预算。
            return Err(ModelFailure::from(category).with_usage(usage.receipt().ok()));
        }
        _ => return Err(protocol_failure(ErrorCategory::Validation)),
    };
    Ok(ModelReply {
        action,
        usage: usage.receipt().map_err(protocol_failure)?,
    })
}

impl Usage {
    fn receipt(&self) -> Result<ModelUsage, ErrorCategory> {
        let actual_total = self
            .prompt_tokens
            .checked_add(self.completion_tokens)
            .ok_or(ErrorCategory::Validation)?;
        // OpenAI 标准字段优先；它缺失或显式为 0 时再用兼容网关的顶层命中字段，避免
        // 「网关把 details 填 0 却另给 hit_tokens」时把缓存命中丢成 0。
        let cached = self
            .prompt_tokens_details
            .as_ref()
            .and_then(|details| details.cached_tokens)
            .filter(|cached| *cached > 0)
            .or(self.prompt_cache_hit_tokens)
            .unwrap_or(0);
        if self.total_tokens.is_some_and(|total| total != actual_total)
            || cached > self.prompt_tokens
        {
            return Err(ErrorCategory::Validation);
        }
        agent_model_inference_support::observation::record_model_cache_creation(
            self.cache_creation_input_tokens
                .as_ref()
                .and_then(serde_json::Value::as_u64),
        );
        Ok(ModelUsage {
            input_tokens: self.prompt_tokens,
            output_tokens: self.completion_tokens,
            cached_input_tokens: cached,
            cost_micros: 0,
        })
    }
}
