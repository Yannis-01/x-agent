//! OpenAI Chat Completions 协议编解码。

use bytes::Bytes;
use core_contracts::{
    ErrorCategory, KernelMessage, KernelModelRequest, ModelAction, ModelFailure, ModelReply,
    ModelUsage, TextOperation, TextToolFeedback,
};
use model_inference_support::{
    MAX_REQUEST_BYTES, WireModelControls, embedded_failure, protocol_failure,
    tools::{self, WireCall},
};
use serde::{Deserialize, Serialize, de::IgnoredAny};
use tool_execution_contracts::services::TextToolCatalog;

mod codec;
mod structured;
pub mod streaming;
pub use codec::{OpenAiChatCodec, PATH};
pub use model_inference_support::WireModelControls as ModelControls;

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
    stop: Option<&'a [String]>,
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
    encode_with_schemas(request, options, None, None)
}

fn encode_with_schemas(
    request: &KernelModelRequest<'_>,
    options: ChatOptions<'_>,
    schemas: Option<&[model_access_contracts::inference::ToolSchema]>,
    stop: Option<&[String]>,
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

    // 先限制明文和消息数，再校验 JSON 转义后的字节数。
    let mut size = model.len();
    let mut messages = Vec::new();
    let mut expected_feedback = None;
    for message in request.messages {
        size = size.saturating_add(message.text_size());
        if size > MAX_REQUEST_BYTES {
            return Err(ErrorCategory::ResourceExhausted);
        }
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
    let encoded = serde_json::to_vec(&ChatRequest {
        model,
        messages,
        max_tokens: output_tokens.filter(|_| !controls.modern_chat_budget),
        max_completion_tokens: output_tokens.filter(|_| controls.modern_chat_budget),
        temperature: controls.temperature,
        top_p: controls.top_p,
        stop,
        reasoning_effort: controls.reasoning_effort,
        stream: streaming,
        stream_options: streaming.then_some(StreamOptions {
            include_usage: true,
        }),
        tools: schemas.map_or_else(
            || {
                enabled_tools
                    .iter()
                    .copied()
                    .map(|op| tools::schema(tool_catalog, op))
                    .collect()
            },
            |schemas| {
                schemas
                    .iter()
                    .map(|tool| {
                        serde_json::json!({
                            "type": "function",
                            "function": {
                                "name": tool.name,
                                "description": tool.description,
                                "parameters": tool.input_schema,
                                "strict": tool.strict.unwrap_or(true),
                            },
                        })
                    })
                    .collect()
            },
        ),
        thinking: controls.enable_thinking.map(|enabled| Thinking {
            kind: if enabled { "enabled" } else { "disabled" },
        }),
    })
    .map_err(|_| ErrorCategory::Internal)?;
    if encoded.len() > MAX_REQUEST_BYTES {
        return Err(ErrorCategory::ResourceExhausted);
    }
    Ok(encoded.into())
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
}

#[derive(Deserialize)]
struct PromptTokens {
    cached_tokens: Option<u64>,
}

pub fn decode(body: &[u8], enabled_tools: &[TextOperation]) -> Result<ModelReply, ModelFailure> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Outcome {
        Failure { error: EmbeddedError },
        Success(ChatResponse),
    }
    let ChatResponse {
        choices: [choice],
        usage,
    } = match serde_json::from_slice(body)
        .map_err(|_| protocol_failure(ErrorCategory::Validation))?
    {
        Outcome::Failure { error } => return Err(embedded_failure(error.code.as_deref())),
        Outcome::Success(response) => response,
    };
    let ReplyMessage {
        role,
        content,
        tool_calls,
        function_call,
    } = choice.message;
    if role != "assistant" || function_call.is_some() {
        return Err(protocol_failure(ErrorCategory::Validation));
    }
    finalize(
        &choice.finish_reason,
        content,
        tool_calls,
        usage,
        enabled_tools,
    )
}

#[derive(Deserialize)]
struct EmbeddedError {
    code: Option<String>,
}

fn finalize(
    finish_reason: &str,
    content: Option<String>,
    tool_calls: Option<Vec<WireCall>>,
    usage: Usage,
    enabled_tools: &[TextOperation],
) -> Result<ModelReply, ModelFailure> {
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
        let cached = self
            .prompt_tokens_details
            .as_ref()
            .and_then(|details| details.cached_tokens)
            .unwrap_or(0);
        if self.total_tokens.is_some_and(|total| total != actual_total)
            || cached > self.prompt_tokens
        {
            return Err(ErrorCategory::Validation);
        }
        Ok(ModelUsage {
            input_tokens: self.prompt_tokens,
            output_tokens: self.completion_tokens,
            cached_input_tokens: cached,
            cost_micros: 0,
        })
    }
}
