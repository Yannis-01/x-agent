//! Chat Completions SSE 只在终止标记和用量回执齐全后产生最终动作。

use super::{EmbeddedError, Usage, finalize};
use core_contracts::{
    ErrorCategory, ModelChunk, ModelChunkStream, ModelFailure, ModelFailureDetail, ModelReply,
    ModelStreamHeader, TextOperation,
};
use futures_util::{StreamExt, stream};
use model_inference_support::{
    WireFrames, completed_block, embedded_failure, error_code, protocol_failure, tools::WireCall,
};
use serde::{Deserialize, de::IgnoredAny};

const MAX_TOOL_ARGUMENT_BYTES: usize = 512 * 1024;
const MAX_MODEL_TEXT_BYTES: usize = 1024 * 1024;
const CONTENT_BLOCK_INDEX: u32 = 0;

#[derive(Deserialize)]
pub(super) struct Chunk {
    pub(super) id: Option<String>,
    pub(super) model: Option<String>,
    #[serde(default)]
    pub(super) choices: Vec<Choice>,
    pub(super) usage: Option<Usage>,
    pub(super) error: Option<EmbeddedError>,
}

#[derive(Deserialize)]
pub(super) struct Choice {
    pub(super) index: u32,
    pub(super) delta: Delta,
    pub(super) finish_reason: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct Delta {
    pub(super) role: Option<String>,
    pub(super) content: Option<String>,
    pub(super) reasoning_content: Option<serde_json::Value>,
    pub(super) reasoning: Option<serde_json::Value>,
    pub(super) tool_calls: Option<Vec<ToolDelta>>,
    pub(super) function_call: Option<IgnoredAny>,
}

#[derive(Deserialize)]
pub(super) struct ToolDelta {
    pub(super) index: u32,
    pub(super) id: Option<String>,
    #[serde(rename = "type")]
    pub(super) kind: Option<String>,
    pub(super) function: Option<FunctionDelta>,
}

#[derive(Default, Deserialize)]
pub(super) struct FunctionDelta {
    pub(super) name: Option<String>,
    pub(super) arguments: Option<String>,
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
    started: bool,
    text: Option<String>,
    tool: Option<Tool>,
    finish_reason: Option<String>,
    usage: Option<Usage>,
}

struct StreamingCompletion<'a> {
    frames: WireFrames<'a>,
    completion: Completion,
    pending_text: Option<String>,
    enabled_tools: &'a [TextOperation],
    usage_mode: UsageMode,
    check_active: Box<dyn Fn() -> Result<(), ErrorCategory> + Send + 'a>,
}

#[derive(Clone, Copy)]
pub enum UsageMode {
    Strict,
    GatewayFinal,
}

enum Progress {
    Start(ModelStreamHeader, Option<String>),
    Text(String),
    Done,
}

pub fn decode_frames<'a>(
    frames: WireFrames<'a>,
    enabled_tools: &'a [TextOperation],
    usage_mode: UsageMode,
    check_active: impl Fn() -> Result<(), ErrorCategory> + Send + 'a,
) -> ModelChunkStream<'a> {
    let state = StreamingCompletion {
        frames,
        completion: Completion::default(),
        pending_text: None,
        enabled_tools,
        usage_mode,
        check_active: Box::new(check_active),
    };
    Box::pin(
        stream::unfold(Some(state), |state| async move {
            let mut state = state?;
            Some(match state.advance().await {
                Ok(Progress::Start(header, text)) => {
                    state.pending_text = text;
                    ([Some(ModelChunk::BlockStart(header)), None], Some(state))
                }
                Ok(Progress::Text(text)) => ([Some(text_delta(text)), None], Some(state)),
                Ok(Progress::Done) => {
                    let result = state.completion.finish(state.enabled_tools);
                    let block = result.as_ref().ok().map(completed_block);
                    ([block, Some(ModelChunk::Finish(result))], None)
                }
                Err(error) => ([Some(ModelChunk::Finish(Err(error))), None], None),
            })
        })
        .flat_map(|batch| stream::iter(batch.into_iter().flatten())),
    )
}

fn text_delta(text: String) -> ModelChunk {
    ModelChunk::TextDelta {
        block_index: CONTENT_BLOCK_INDEX,
        text,
    }
}

/// Decode the shared Chat SSE envelope. Only the protocol terminator maps to None.
pub(super) fn parse_frame(
    frame: model_access_contracts::inference::Frame,
) -> Result<Option<Chunk>, ModelFailure> {
    if frame.event.as_deref() == Some("error") {
        let error = serde_json::from_slice::<serde_json::Value>(&frame.data).ok();
        return Err(embedded_failure(error.as_ref().and_then(error_code)));
    }
    if frame.data.as_slice() == b"[DONE]" {
        return Ok(None);
    }
    let chunk: Chunk = serde_json::from_slice(&frame.data)
        .map_err(|_| protocol_failure(ErrorCategory::Validation))?;
    if let Some(error) = &chunk.error {
        return Err(embedded_failure(error.code.as_deref()));
    }
    Ok(Some(chunk))
}

/// Accept usage only after a finish reason. Some gateways repeat the final receipt.
pub(super) fn record_usage(
    slot: &mut Option<Usage>,
    usage: Option<Usage>,
    has_finish_reason: bool,
    mode: UsageMode,
) -> Result<(), ErrorCategory> {
    if let Some(usage) = usage {
        if !has_finish_reason {
            return Err(ErrorCategory::Validation);
        }
        if let Some(previous) = slot {
            if matches!(mode, UsageMode::Strict) || previous.receipt()? != usage.receipt()? {
                return Err(ErrorCategory::Validation);
            }
        } else {
            *slot = Some(usage);
        }
    }
    Ok(())
}

impl StreamingCompletion<'_> {
    async fn advance(&mut self) -> Result<Progress, ModelFailure> {
        (self.check_active)()?;
        if let Some(text) = self.pending_text.take() {
            return Ok(Progress::Text(text));
        }
        while let Some(frame) = self.frames.next().await {
            let Some(chunk) = parse_frame(frame?)? else {
                return Ok(Progress::Done);
            };
            if let Some(progress) = self
                .completion
                .accept(chunk, self.usage_mode)
                .map_err(protocol_failure)?
            {
                return Ok(progress);
            }
        }
        Err(ModelFailure::from_detail(ModelFailureDetail::Truncated))
    }
}

/// Metadata, usage and reasoning do not reset the visible-content deadline.
pub fn has_model_content(frame: &model_access_contracts::inference::Frame) -> bool {
    serde_json::from_slice::<Chunk>(&frame.data).is_ok_and(|chunk| {
        chunk.choices.iter().any(|choice| {
            !matches!(
                choice.finish_reason.as_deref(),
                Some("length" | "content_filter")
            ) && (choice
                .delta
                .content
                .as_ref()
                .is_some_and(|text| !text.is_empty())
                || choice.delta.tool_calls.iter().flatten().any(|call| {
                    call.function
                        .as_ref()
                        .and_then(|function| function.arguments.as_ref())
                        .is_some_and(|arguments| !arguments.is_empty())
                }))
        })
    })
}

impl Completion {
    fn accept(
        &mut self,
        chunk: Chunk,
        usage_mode: UsageMode,
    ) -> Result<Option<Progress>, ErrorCategory> {
        let text = match chunk.choices.len() {
            0 if chunk.usage.is_some() => None,
            1 if self.finish_reason.is_none() => {
                let choice = chunk
                    .choices
                    .into_iter()
                    .next()
                    .expect("one choice checked");
                self.accept_choice(choice)?
            }
            _ => return Err(ErrorCategory::Validation),
        };
        record_usage(
            &mut self.usage,
            chunk.usage,
            self.finish_reason.is_some(),
            usage_mode,
        )?;
        let value = if std::mem::replace(&mut self.started, true) {
            text.map(Progress::Text)
        } else {
            Some(Progress::Start(
                ModelStreamHeader {
                    message_id: chunk.id,
                    model_id: chunk.model,
                },
                text,
            ))
        };
        Ok(value)
    }

    fn accept_choice(&mut self, choice: Choice) -> Result<Option<String>, ErrorCategory> {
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
            return Ok(None);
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
        if let Some(text) = delta.content.as_deref() {
            if has_text
                && (self.tool.is_some() || choice.finish_reason.as_deref() == Some("tool_calls"))
            {
                return Err(ErrorCategory::Validation);
            }
            append(
                self.text.get_or_insert_with(String::new),
                text,
                MAX_MODEL_TEXT_BYTES,
            )?;
            // 只广播已解码的可见正文。敏感的推理字段和工具参数从未进入输出通道。
        }
        self.finish_reason = choice.finish_reason;
        Ok(delta.content.filter(|text| !text.is_empty()))
    }

    fn finish(self, enabled_tools: &[TextOperation]) -> Result<ModelReply, ModelFailure> {
        let reason = self
            .finish_reason
            .ok_or_else(|| ModelFailure::from_detail(ModelFailureDetail::Truncated))?;
        let usage = self
            .usage
            .ok_or_else(|| protocol_failure(ErrorCategory::Validation))?;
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

#[cfg(test)]
#[path = "../tests/unit/protocol/streaming/tests.rs"]
mod tests;
