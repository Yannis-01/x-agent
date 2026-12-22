use super::HttpsModelProvider;
use agent_codec_openai_chat::ChatThinking;
use core_contracts::ErrorCategory;
use model_access_contracts::inference::{CallFailure, EncodeContext, ThinkingConfig};
use model_providers_contracts::model_defaults::ThinkingFormat;
use serde_json::Value;

/// A parameter name alone cannot describe the shape of an object such as `thinking`.
pub(super) fn advertised_format(parameters: &Value) -> Option<ThinkingFormat> {
    let parameters = parameters.as_array()?;
    let has = |name| {
        parameters
            .iter()
            .any(|parameter| parameter.as_str() == Some(name))
    };
    match (
        has("enable_thinking"),
        has("reasoning_effort"),
        has("thinking"),
    ) {
        (true, false, false) => Some(ThinkingFormat::Qwen),
        (false, true, false) => Some(ThinkingFormat::OpenAi),
        _ => None,
    }
}

impl HttpsModelProvider {
    pub(super) fn chat_thinking<'a>(
        &self,
        context: &'a EncodeContext,
    ) -> Result<ChatThinking<'a>, CallFailure> {
        let enabled = context
            .controls
            .thinking
            .map(|mode| mode != ThinkingConfig::Disabled);
        let effort = context
            .controls
            .effort_value
            .as_ref()
            .map(|value| value.0.as_str());
        let invalid = |code: &'static str| {
            agent_telemetry::event!(Debug, "could not encode Chat Completions thinking controls");
            tracing::debug!(
                { "error.type" = code },
                "could not encode Chat Completions thinking controls"
            );
            let mut failure = CallFailure::from(ErrorCategory::Validation);
            failure.error_code = Some(code.to_owned());
            failure
        };
        if enabled.is_none() && effort.is_none() {
            return Ok(ChatThinking::Unspecified);
        }
        if effort == Some("none") && enabled == Some(true) {
            return Err(invalid("conflicting_thinking_controls"));
        }
        let enabled = enabled.unwrap_or(effort != Some("none"));
        let builtin = self.builtin_thinking();
        let format = self
            .defaults
            .thinking_format
            .or(builtin.map(|(format, _)| format));
        let active_effort = effort.filter(|_| enabled);
        match format {
            Some(ThinkingFormat::DeepSeek) => Ok(ChatThinking::DeepSeek {
                enabled,
                effort: active_effort,
            }),
            Some(ThinkingFormat::Qwen) if active_effort.is_none() => {
                Ok(ChatThinking::Qwen(enabled))
            }
            Some(ThinkingFormat::OpenAi) if enabled => active_effort
                .map(ChatThinking::OpenAi)
                .ok_or_else(|| invalid("reasoning_effort_required")),
            Some(ThinkingFormat::OpenAi)
                if self
                    .defaults
                    .reasoning_effort_none
                    .unwrap_or(builtin == Some((ThinkingFormat::OpenAi, true))) =>
            {
                Ok(ChatThinking::OpenAi("none"))
            }
            Some(_) => Err(invalid("unsupported_thinking_control")),
            None => Err(invalid("unknown_thinking_format")),
        }
    }

    pub(super) fn builtin_thinking(&self) -> Option<(ThinkingFormat, bool)> {
        if self.endpoint.port_u16().is_some_and(|port| port != 443) {
            return None;
        }
        let path = self.endpoint.path();
        match self.endpoint.host()?.to_ascii_lowercase().as_str() {
            "api.deepseek.com" if matches!(path, "/chat/completions" | "/v1/chat/completions") => {
                Some((ThinkingFormat::DeepSeek, false))
            }
            "api.openai.com" if path == "/v1/chat/completions" => match self.model.as_str() {
                "gpt-5.1"
                | "gpt-5.1-2025-11-13"
                | "gpt-5.2"
                | "gpt-5.2-2025-12-11"
                | "gpt-5.4"
                | "gpt-5.4-mini"
                | "gpt-5.4-nano"
                | "gpt-5.5"
                | "gpt-5.4-2026-03-05"
                | "gpt-5.4-mini-2026-03-17"
                | "gpt-5.4-nano-2026-03-17"
                | "gpt-5.5-2026-04-23" => Some((ThinkingFormat::OpenAi, true)),
                "gpt-5"
                | "gpt-5-mini"
                | "gpt-5-nano"
                | "gpt-5-2025-08-07"
                | "gpt-5-mini-2025-08-07"
                | "gpt-5-nano-2025-08-07"
                | "o3"
                | "o4-mini"
                | "o3-mini"
                | "o1"
                | "o1-2024-12-17"
                | "o3-2025-04-16"
                | "o4-mini-2025-04-16"
                | "o3-mini-2025-01-31"
                | "gpt-6-astra"
                | "gpt-6.1-sol"
                | "gpt-6.2-astra"
                | "gpt-6.2-sol" => Some((ThinkingFormat::OpenAi, false)),
                _ => None,
            },
            "dashscope.aliyuncs.com" | "dashscope-intl.aliyuncs.com"
                if path == "/compatible-mode/v1/chat/completions"
                    && matches!(
                        self.model.as_str(),
                        "qwen-plus"
                            | "qwen-plus-latest"
                            | "qwen-flash"
                            | "qwen3.5-plus"
                            | "qwen3.5-flash"
                            | "qwen3.6-plus"
                            | "qwen3.6-flash"
                            | "qwen3.7-max"
                            | "qwen3.7-plus"
                            | "qwen3.7-flash"
                            | "qwen3.8-max"
                    ) =>
            {
                Some((ThinkingFormat::Qwen, false))
            }
            _ => None,
        }
    }
}
