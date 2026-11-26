//! Chat Completions SSE 只在终止标记和用量回执齐全后产生最终动作。

use super::{Usage, finalize, tools::WireCall};
use agent_contracts::{CallContext, ErrorCategory};
use agent_contracts::{ModelFailure, ModelReply, TextOperation};
use http_body_util::{BodyExt, Limited};
use hyper::body::Incoming;
use serde::{Deserialize, de::IgnoredAny};
use std::{ops::ControlFlow, time::Instant};

mod sse;

const MAX_TOOL_ARGUMENT_BYTES: usize = 512 * 1024;
const MAX_MODEL_TEXT_BYTES: usize = 1024 * 1024;

#[derive(Deserialize)]
struct Chunk {
    #[serde(default)]
    choices: Vec<Choice>,
    usage: Option<Usage>,
    error: Option<IgnoredAny>,
}

#[derive(Deserialize)]
struct Choice {
    index: u32,
    delta: Delta,
    finish_reason: Option<String>,
}

#[derive(Deserialize)]
struct Delta {
    role: Option<String>,
    content: Option<String>,
    tool_calls: Option<Vec<ToolDelta>>,
    function_call: Option<IgnoredAny>,
}

#[derive(Deserialize)]
struct ToolDelta {
    index: u32,
    id: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    function: Option<FunctionDelta>,
}

#[derive(Deserialize)]
struct FunctionDelta {
    name: Option<String>,
    arguments: Option<String>,
}

#[derive(Default)]
struct Tool {
    id: String,
    declared_function: bool,
    name: String,
    arguments: String,
}

#[derive(Default)]
struct Completion {
    text: Option<String>,
    tool: Option<Tool>,
    finish_reason: Option<String>,
    usage: Option<Usage>,
}

pub(crate) async fn consume(
    mut body: Limited<Incoming>,
    enabled_tools: &[TextOperation],
    context: &CallContext,
) -> Result<Result<ModelReply, ModelFailure>, ErrorCategory> {
    let mut sse = sse::Decoder::default();
    let mut completion = Completion::default();
    while let Some(frame) = body.frame().await {
        let frame = frame.map_err(crate::transport::body_error)?;
        let Ok(data) = frame.into_data() else {
            continue;
        };
        let progress = sse.push(&data, |value, error_event| {
            if context.is_cancelled() {
                return Err(ErrorCategory::Cancelled);
            }
            if Instant::now() >= context.deadline {
                return Err(ErrorCategory::Timeout);
            }
            if error_event {
                return Err(ErrorCategory::Unavailable);
            }
            if value == b"[DONE]" {
                return Ok(ControlFlow::Break(()));
            }
            completion.accept(value, |text| context.emit_token(text))?;
            Ok(ControlFlow::Continue(()))
        })?;
        if progress.is_break() {
            return Ok(completion.finish(enabled_tools));
        }
    }
    // 连接提前结束时，即使曾收到文字或候选用量，也没有可结算的完整回执。
    Err(ErrorCategory::Unavailable)
}

impl Completion {
    fn accept(&mut self, value: &[u8], emit: impl FnOnce(&str)) -> Result<(), ErrorCategory> {
        let chunk: Chunk = serde_json::from_slice(value).map_err(|_| ErrorCategory::Validation)?;
        if chunk.error.is_some() {
            return Err(ErrorCategory::Unavailable);
        }
        if chunk.usage.is_some()
            && (self.usage.is_some()
                || (self.finish_reason.is_none()
                    && chunk
                        .choices
                        .first()
                        .is_none_or(|choice| choice.finish_reason.is_none())))
        {
            return Err(ErrorCategory::Validation);
        }
        match chunk.choices.len() {
            0 if chunk.usage.is_some() => {}
            1 if self.finish_reason.is_none() => {
                let choice = chunk
                    .choices
                    .into_iter()
                    .next()
                    .expect("one choice checked");
                self.accept_choice(choice, emit)?;
            }
            _ => return Err(ErrorCategory::Validation),
        }
        if let Some(usage) = chunk.usage {
            self.usage = Some(usage);
        }
        Ok(())
    }

    fn accept_choice(
        &mut self,
        choice: Choice,
        emit: impl FnOnce(&str),
    ) -> Result<(), ErrorCategory> {
        let delta = choice.delta;
        if choice.index != 0
            || delta
                .role
                .as_deref()
                .is_some_and(|role| role != "assistant")
            || delta.function_call.is_some()
            || choice.finish_reason.as_deref().is_some_and(|reason| {
                !matches!(reason, "stop" | "tool_calls" | "length" | "content_filter")
            })
        {
            return Err(ErrorCategory::Validation);
        }
        if matches!(
            choice.finish_reason.as_deref(),
            Some("length" | "content_filter")
        ) {
            // 已明确拒绝的终止帧不追加正文或工具片段，后续只核对用量和终止标记。
            self.finish_reason = choice.finish_reason;
            return Ok(());
        }
        let has_text = delta
            .content
            .as_deref()
            .is_some_and(|text| !text.is_empty());
        if let Some(calls) = delta.tool_calls.filter(|calls| !calls.is_empty()) {
            if has_text || self.text.as_deref().is_some_and(|text| !text.is_empty()) {
                return Err(ErrorCategory::Validation);
            }
            let [call]: [ToolDelta; 1] = calls.try_into().map_err(|_| ErrorCategory::Validation)?;
            self.tool.get_or_insert_with(Tool::default).append(call)?;
        }
        if let Some(text) = delta.content {
            if has_text
                && (self.tool.is_some() || choice.finish_reason.as_deref() == Some("tool_calls"))
            {
                return Err(ErrorCategory::Validation);
            }
            append(
                self.text.get_or_insert_with(String::new),
                &text,
                MAX_MODEL_TEXT_BYTES,
            )?;
            // 只广播已解码的可见正文。敏感的推理字段和工具参数从未进入输出通道。
            if has_text {
                emit(&text);
            }
        }
        self.finish_reason = choice.finish_reason;
        Ok(())
    }

    fn finish(self, enabled_tools: &[TextOperation]) -> Result<ModelReply, ModelFailure> {
        let reason = self.finish_reason.ok_or(ErrorCategory::Validation)?;
        let usage = self.usage.ok_or(ErrorCategory::Validation)?;
        let calls = self.tool.map(|tool| vec![tool.into_wire()]);
        finalize(&reason, self.text, calls, usage, enabled_tools)
    }
}

impl Tool {
    fn append(&mut self, call: ToolDelta) -> Result<(), ErrorCategory> {
        if call.index != 0 {
            return Err(ErrorCategory::Validation);
        }
        if let Some(kind) = call.kind {
            if kind != "function" {
                return Err(ErrorCategory::Validation);
            }
            self.declared_function = true;
        }
        if let Some(id) = call.id {
            append(&mut self.id, &id, 128)?;
        }
        if let Some(function) = call.function {
            if let Some(name) = function.name {
                append(&mut self.name, &name, 128)?;
            }
            if let Some(arguments) = function.arguments {
                append(&mut self.arguments, &arguments, MAX_TOOL_ARGUMENT_BYTES)?;
            }
        }
        Ok(())
    }

    fn into_wire(self) -> WireCall {
        WireCall::from_fragments(
            self.id,
            if self.declared_function {
                "function"
            } else {
                ""
            }
            .into(),
            self.name,
            self.arguments,
        )
    }
}

fn append(output: &mut String, value: &str, max: usize) -> Result<(), ErrorCategory> {
    if output.len().saturating_add(value.len()) > max {
        return Err(ErrorCategory::ResourceExhausted);
    }
    output.push_str(value);
    Ok(())
}
