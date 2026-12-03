//! Chat Completions 的文本和 Token 用量转换。

use bytes::Bytes;
use core_contracts::{
    CallContext, ErrorCategory, KernelMessage, KernelModelRequest, ModelAction, ModelChunkStream,
    ModelFailure, ModelFailureDetail, ModelReply, ModelUsage, ProtocolFeatures, TextOperation,
    TextToolFeedback,
};
use http::StatusCode;
use hyper::body::Body;
use serde::{Deserialize, Serialize, de::IgnoredAny};
use std::error::Error;
use tool_execution_contracts::services::TextToolCatalog;

mod registry;
mod responses;
pub(super) mod streaming;
mod tools;
pub(crate) use registry::HttpsCodec;
pub use registry::{HttpsCodecHandle, HttpsCodecRegistrationError, HttpsCodecRegistry};
pub(crate) use tool_execution_contracts::services::{
    TEXT_OPERATIONS as TOOLS, text_tool_name as tool_name,
};
use tools::WireCall;

pub(super) const MAX_REQUEST_BYTES: usize = 256 * 1024;

/// 固定的 OpenAI 兼容接口。一次调用不会切换协议。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HttpsModelProtocol {
    OpenAiChat,
    OpenAiResponses,
}

impl HttpsModelProtocol {
    pub fn profile(self) -> &'static str {
        match self {
            Self::OpenAiChat => "openai-chat",
            Self::OpenAiResponses => "openai-responses",
        }
    }

    pub(super) fn protocol_features(self) -> ProtocolFeatures {
        ProtocolFeatures {
            block_stop_events: self == Self::OpenAiResponses,
            system_as_message: self == Self::OpenAiChat,
            usage_in_stream: true,
            streaming_same_endpoint: true,
            ..ProtocolFeatures::default()
        }
    }

    pub(super) fn path(self) -> &'static str {
        match self {
            Self::OpenAiChat => "/chat/completions",
            Self::OpenAiResponses => "/responses",
        }
    }

    pub(super) fn encode(
        self,
        request: &KernelModelRequest<'_>,
        options: ChatOptions<'_>,
    ) -> Result<Bytes, ErrorCategory> {
        match self {
            Self::OpenAiChat => encode(request, options),
            Self::OpenAiResponses => responses::encode(
                request,
                options.model,
                options.tools,
                options.tool_catalog,
                options.streaming,
            ),
        }
    }

    pub(super) fn decode(
        self,
        bytes: &[u8],
        enabled_tools: &[TextOperation],
    ) -> Result<ModelReply, ModelFailure> {
        match self {
            Self::OpenAiChat => decode(bytes, enabled_tools),
            Self::OpenAiResponses => responses::decode(bytes, enabled_tools),
        }
    }

    pub(super) fn normalize_http_failure(
        self,
        status: StatusCode,
        body: Option<&[u8]>,
    ) -> ModelFailure {
        match self {
            Self::OpenAiChat | Self::OpenAiResponses => normalize_http_failure(status, body),
        }
    }

    pub(super) fn chunks<'a, B>(
        self,
        body: B,
        enabled_tools: &'a [TextOperation],
        context: CallContext,
        mode: streaming::UsageMode,
        timers: streaming::SseTimers,
    ) -> ModelChunkStream<'a>
    where
        B: Body<Data = Bytes> + Send + Unpin + 'a,
        B::Error: Into<Box<dyn Error + Send + Sync>>,
    {
        match self {
            Self::OpenAiChat => {
                streaming::chunks_with_timers(body, enabled_tools, context, mode, timers)
            }
            Self::OpenAiResponses => {
                responses::chunks_with_timers(body, enabled_tools, context, timers)
            }
        }
    }
}

pub(super) fn status_failure(status: StatusCode) -> Option<ErrorCategory> {
    if status.is_success() {
        return None;
    }
    Some(match status {
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => ErrorCategory::PermissionDenied,
        StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY => ErrorCategory::Validation,
        StatusCode::NOT_FOUND => ErrorCategory::NotFound,
        StatusCode::REQUEST_TIMEOUT | StatusCode::GATEWAY_TIMEOUT => ErrorCategory::Timeout,
        StatusCode::PAYLOAD_TOO_LARGE => ErrorCategory::ResourceExhausted,
        StatusCode::TOO_MANY_REQUESTS => ErrorCategory::RateLimited,
        _ => ErrorCategory::Unavailable,
    })
}

pub(super) fn normalize_http_failure(status: StatusCode, body: Option<&[u8]>) -> ModelFailure {
    let response: Option<serde_json::Value> =
        body.and_then(|body| serde_json::from_slice(body).ok());
    let detail = response.as_ref().and_then(error_code);
    let detail = match (status, detail) {
        (
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN,
            Some("invalid_api_key" | "auth_expired" | "token_expired"),
        ) => Some(ModelFailureDetail::AuthExpired),
        (StatusCode::TOO_MANY_REQUESTS, Some("insufficient_quota" | "quota_exceeded")) => {
            Some(ModelFailureDetail::QuotaExhausted)
        }
        (
            StatusCode::BAD_REQUEST
            | StatusCode::UNPROCESSABLE_ENTITY
            | StatusCode::PAYLOAD_TOO_LARGE,
            Some("context_length_exceeded" | "context_window_exceeded"),
        ) => Some(ModelFailureDetail::ContextWindowExceeded),
        (
            StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY,
            Some("output_limit_exceeds_window"),
        ) => Some(ModelFailureDetail::OutputLimitExceedsWindow),
        (StatusCode::PAYLOAD_TOO_LARGE, _)
        | (
            StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY,
            Some("request_too_large" | "request_payload_too_large"),
        ) => Some(ModelFailureDetail::RequestPayloadTooLarge),
        (StatusCode::SERVICE_UNAVAILABLE, Some("server_overloaded" | "overloaded")) => {
            Some(ModelFailureDetail::Overloaded)
        }
        _ => None,
    };
    detail
        .map_or_else(
            || {
                status_failure(status)
                    .unwrap_or(ErrorCategory::Internal)
                    .into()
            },
            ModelFailure::from_detail,
        )
        .with_upstream_status(status.as_u16())
}

fn error_code(value: &serde_json::Value) -> Option<&str> {
    value
        .get("error")
        .unwrap_or(value)
        .get("code")
        .and_then(serde_json::Value::as_str)
}

fn embedded_failure(code: Option<&str>) -> ModelFailure {
    let detail = match code {
        Some("invalid_api_key" | "auth_expired" | "token_expired") => {
            Some(ModelFailureDetail::AuthExpired)
        }
        Some("insufficient_quota" | "quota_exceeded") => Some(ModelFailureDetail::QuotaExhausted),
        Some("context_length_exceeded" | "context_window_exceeded") => {
            Some(ModelFailureDetail::ContextWindowExceeded)
        }
        Some("output_limit_exceeds_window") => Some(ModelFailureDetail::OutputLimitExceedsWindow),
        Some("request_too_large" | "request_payload_too_large") => {
            Some(ModelFailureDetail::RequestPayloadTooLarge)
        }
        Some("server_overloaded" | "overloaded") => Some(ModelFailureDetail::Overloaded),
        _ => None,
    };
    if let Some(detail) = detail {
        return ModelFailure::from_detail(detail);
    }
    match code {
        Some("rate_limit_exceeded") => ErrorCategory::RateLimited.into(),
        Some("insufficient_permissions") => ErrorCategory::PermissionDenied.into(),
        Some("model_not_found") => ErrorCategory::NotFound.into(),
        Some("invalid_prompt") => ErrorCategory::Validation.into(),
        _ => ModelFailure::from_detail(ModelFailureDetail::Protocol),
    }
}

pub(super) fn protocol_failure(category: ErrorCategory) -> ModelFailure {
    if category == ErrorCategory::Validation {
        ModelFailure::from_detail(ModelFailureDetail::Protocol)
    } else {
        category.into()
    }
}

#[derive(Serialize)]
struct ChatRequest<'a> {
    model: &'a str,
    messages: Vec<ChatMessage<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_tokens: Option<u64>,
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

pub(super) struct ChatOptions<'a> {
    pub model: &'a str,
    pub tools: &'a [TextOperation],
    pub streaming: bool,
    pub tool_catalog: &'a TextToolCatalog,
    pub disable_thinking: bool,
}

pub(super) fn encode(
    request: &KernelModelRequest<'_>,
    options: ChatOptions<'_>,
) -> Result<Bytes, ErrorCategory> {
    let ChatOptions {
        model,
        tools: enabled_tools,
        streaming,
        tool_catalog,
        disable_thinking,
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

    let encoded = serde_json::to_vec(&ChatRequest {
        model,
        messages,
        max_tokens: (request.remaining_tokens != u64::MAX).then_some(request.remaining_tokens),
        stream: streaming,
        stream_options: streaming.then_some(StreamOptions {
            include_usage: true,
        }),
        tools: enabled_tools
            .iter()
            .copied()
            .map(|operation| tools::schema(tool_catalog, operation))
            .collect(),
        thinking: disable_thinking.then_some(Thinking { kind: "disabled" }),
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

pub(super) fn decode(
    body: &[u8],
    enabled_tools: &[TextOperation],
) -> Result<ModelReply, ModelFailure> {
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
