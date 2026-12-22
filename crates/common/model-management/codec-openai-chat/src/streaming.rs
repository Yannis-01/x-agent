//! Chat Completions SSE 只在终止标记和用量回执齐全后产生最终动作。

use super::finalize;
use super::{
    Usage,
    reasoning::{Fields, Tags},
};
use agent_model_inference_support::completed_block;
use agent_model_inference_support::observation::{self, Truncation};
use agent_model_inference_support::{UpstreamError, WireFrames, protocol_failure, tools::WireCall};
use core_contracts::{ErrorCategory, ModelFailure, ModelStreamHeader};
use core_contracts::{ModelChunk, ModelChunkStream, TextOperation};
use futures_util::{StreamExt, stream::BoxStream};
use model_access_contracts::inference::{Chunk as OutputChunk, ReasoningDelta, ToolCallDelta};
use serde::{Deserialize, de::IgnoredAny};
use serde_json::Value;
use std::collections::BTreeMap;

const MAX_TOOL_ARGUMENT_BYTES: usize = 512 * 1024;
const MAX_MODEL_TEXT_BYTES: usize = 1024 * 1024;

#[derive(Deserialize)]
struct Chunk<C = Choice> {
    id: Option<String>,
    model: Option<String>,
    #[serde(default = "Vec::new")]
    choices: Vec<C>,
    usage: Option<Usage>,
    error: Option<UpstreamError>,
}

// Some gateways repeat the choice with a usage snapshot or delayed output.
// Relax the shape only after finish, without admitting more tool fragments.
#[derive(Deserialize)]
struct TailChoice {
    index: Option<u32>,
    finish_reason: Option<String>,
    logprobs: Option<IgnoredAny>,
    delta: Option<TailDelta>,
    #[serde(flatten)]
    extensions: BTreeMap<String, Value>,
}

#[derive(Deserialize)]
struct TailDelta {
    role: Option<String>,
    content: Option<String>,
    #[serde(flatten)]
    reasoning: Fields,
    tool_calls: Option<Vec<IgnoredAny>>,
    function_call: Option<IgnoredAny>,
    refusal: Option<String>,
    #[serde(flatten)]
    extensions: BTreeMap<String, Value>,
}

// Accept flags, counters and explicit metadata, but never silently swallow
// text or structured output under an unfamiliar field name.
fn metadata_only(fields: &BTreeMap<String, Value>) -> bool {
    fields.iter().all(|(key, value)| match value {
        Value::Null | Value::Bool(_) | Value::Number(_) => true,
        Value::String(text) => text.is_empty(),
        Value::Array(items) => items.is_empty(),
        Value::Object(object) => object.is_empty() || key == "metadata",
    })
}

impl TailChoice {
    fn into_delta(self, finish: &str) -> Result<Option<Delta>, ErrorCategory> {
        if self.index.is_some_and(|index| index != 0)
            || self
                .finish_reason
                .as_deref()
                .is_some_and(|reason| reason != finish)
            || self.logprobs.is_some()
            || !metadata_only(&self.extensions)
        {
            return Err(ErrorCategory::Validation);
        }
        let Some(delta) = self.delta else {
            return Ok(None);
        };
        if !matches!(delta.role.as_deref(), None | Some("assistant"))
            || !delta.reasoning.valid_tail()
            || delta.tool_calls.is_some_and(|calls| !calls.is_empty())
            || delta.function_call.is_some()
            || delta.refusal.is_some_and(|text| !text.is_empty())
            || !metadata_only(&delta.extensions)
        {
            return Err(ErrorCategory::Validation);
        }
        let content = delta.content.filter(|text| !text.is_empty());
        if content.is_none() && delta.reasoning.text().is_none() {
            return Ok(None);
        }
        if !matches!(finish, "stop" | "tool_calls") {
            return Err(ErrorCategory::Validation);
        }
        Ok(Some(Delta {
            content,
            reasoning: delta.reasoning,
            role: None,
            tool_calls: None,
            function_call: None,
        }))
    }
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
    #[serde(flatten)]
    reasoning: Fields,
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

#[derive(Default, Deserialize)]
struct FunctionDelta {
    name: Option<String>,
    arguments: Option<String>,
}

/// Chat SSE 流的用量回执校验策略。
#[derive(Clone, Copy)]
pub enum UsageMode {
    /// 每个响应最多接受一份用量回执。
    Strict,
    /// 网关可刷新累计用量，以最后一份合法快照结算。完整响应允许正常 EOF。
    GatewayFinal,
}

#[derive(Default)]
pub(super) struct ToolFragments {
    id: String,
    name: String,
    arguments: String,
    kind: String,
}

#[derive(Default)]
pub(super) struct ReplyFragments {
    pub(super) text: Option<String>,
    pub(super) reasoning: String,
    pub(super) tools: BTreeMap<u32, ToolFragments>,
    pub(super) text_index: Option<u32>,
    pub(super) reasoning_index: Option<u32>,
    pub(super) finish_reason: Option<String>,
    pub(super) usage: Option<Usage>,
    tags: Tags,
    native_reasoning: bool,
}

// Reserve the first two indices for text and reasoning.
const FIRST_TOOL_INDEX: u32 = 2;
const MAX_STREAM_BYTES: usize = 16 * 1024 * 1024;

pub(super) enum SseEvent {
    Start(ModelStreamHeader),
    Delta(OutputChunk),
    Done(ReplyFragments),
}

/// 为内核固定文本工具路径投影 Chat 帧。共享解码器组装响应，这层只交付正文增量、
/// 完整内容块和终态，并在交付完成结果前释放上游帧流。
pub fn decode_frames<'a>(
    frames: WireFrames<'a>,
    enabled_tools: &'a [TextOperation],
    usage_mode: UsageMode,
    check_active: impl Fn() -> Result<(), ErrorCategory> + Send + 'a,
) -> ModelChunkStream<'a> {
    let mut events = read_sse(frames, usage_mode, None, check_active);
    Box::pin(async_stream::stream! {
        while let Some(event) = events.next().await {
            let result = match event {
                Ok(SseEvent::Start(header)) => {
                    yield ModelChunk::Start(header);
                    continue;
                }
                Ok(SseEvent::Delta(OutputChunk::TextDelta { block_index, text })) => {
                    yield ModelChunk::TextDelta { block_index, text };
                    continue;
                }
                Ok(SseEvent::Delta(_)) => continue,
                Ok(SseEvent::Done(reply)) => reply.finish_text(enabled_tools),
                Err(error) => Err(error),
            };
            // The caller may retain the output stream after the final batch.
            drop(events);
            if let Ok(reply) = &result {
                yield completed_block(reply);
            }
            yield ModelChunk::Finish(result);
            return;
        }
    })
}

/// 逐帧解析 Chat SSE，累积回复及用量并立即发出本帧增量。
/// 网关正常 EOF 与 `[DONE]` 共用终态校验，只有实际收到标记才记录 terminal_received。
pub(super) fn read_sse<'a>(
    mut frames: WireFrames<'a>,
    usage_mode: UsageMode,
    structured_tags: Option<Tags>,
    check_active: impl Fn() -> Result<(), ErrorCategory> + Send + 'a,
) -> BoxStream<'a, Result<SseEvent, ModelFailure>> {
    Box::pin(async_stream::try_stream! {
        let fixed_text_tools = structured_tags.is_none();
        let mut reply = ReplyFragments { tags: structured_tags.unwrap_or_default(), ..Default::default() };
        let mut started = false;
        let mut bytes = 0usize;
        loop {
            check_active().map_err(ModelFailure::from)?;
            let next = frames.next().await;
            if next.is_none() && matches!(usage_mode, UsageMode::GatewayFinal)
                && matches!(reply.finish_reason.as_deref(), Some("stop" | "tool_calls"))
                && reply.usage.is_some()
            {
                check_active().map_err(ModelFailure::from)?;
                yield SseEvent::Done(reply);
                return;
            }
            let frame = next
                .unwrap_or_else(|| Err(Truncation::MissingTerminal.failure()))
                .map_err(|error| {
                    if fixed_text_tools { error } else { reply.preserve_usage(error) }
                })?;
            if !fixed_text_tools {
                bytes = bytes.saturating_add(frame.data.len());
                if bytes > MAX_STREAM_BYTES {
                    Err(ModelFailure::from(ErrorCategory::ResourceExhausted))?;
                }
            }
            let gateway_finish = reply.finish_reason.as_deref().filter(|_| matches!(usage_mode, UsageMode::GatewayFinal));
            let Some(frame) = parse_frame(frame, gateway_finish)? else {
                observation::record_terminal();
                yield SseEvent::Done(reply);
                return;
            };
            let deltas = reply.accept(frame.choices, frame.usage, usage_mode, fixed_text_tools)
                .map_err(protocol_failure);
            // The fixed-tool path exposes a header only after validating its frame.
            if !started && (!fixed_text_tools || deltas.is_ok()) {
                started = true;
                yield SseEvent::Start(ModelStreamHeader {
                    message_id: frame.id,
                    model_id: frame.model,
                });
            }
            for delta in deltas? {
                check_active().map_err(ModelFailure::from)?;
                yield SseEvent::Delta(delta);
            }
        }
    })
}

/// Decode the shared Chat SSE envelope. Only the protocol terminator maps to None.
fn parse_frame(
    frame: model_access_contracts::inference::Frame,
    gateway_finish: Option<&str>,
) -> Result<Option<Chunk>, ModelFailure> {
    if frame.event.as_deref() == Some("error") {
        let error = UpstreamError::from_body(&frame.data).unwrap_or_default();
        return Err(error.embedded_failure());
    }
    if frame.data.as_slice() == b"[DONE]" {
        return Ok(None);
    }
    if let Some(finish) = gateway_finish {
        let mut tail: Chunk<TailChoice> = parse_chunk(&frame.data)?;
        if tail.choices.len() > 1 {
            return Err(protocol_failure(ErrorCategory::Validation));
        }
        let mut choices = Vec::new();
        if let Some(choice) = tail.choices.pop() {
            match choice.into_delta(finish).map_err(protocol_failure)? {
                Some(delta) => choices.push(Choice {
                    index: 0,
                    delta,
                    finish_reason: None,
                }),
                None if tail.usage.is_some() => {}
                None => return Err(protocol_failure(ErrorCategory::Validation)),
            }
        }
        return Ok(Some(Chunk {
            choices,
            id: tail.id,
            model: tail.model,
            usage: tail.usage,
            error: tail.error,
        }));
    }
    parse_chunk(&frame.data).map(Some)
}

fn parse_chunk<C: serde::de::DeserializeOwned>(data: &[u8]) -> Result<Chunk<C>, ModelFailure> {
    let chunk: Chunk<C> =
        serde_json::from_slice(data).map_err(|_| protocol_failure(ErrorCategory::Validation))?;
    if let Some(error) = &chunk.error {
        return Err(error.embedded_failure());
    }
    Ok(chunk)
}

// Snapshots are cumulative. Validate each one and settle only the last.
fn record_usage(
    slot: &mut Option<Usage>,
    usage: Option<Usage>,
    has_finish_reason: bool,
    mode: UsageMode,
) -> Result<(), ErrorCategory> {
    let Some(usage) = usage else {
        return Ok(());
    };
    if matches!(mode, UsageMode::Strict) && (!has_finish_reason || slot.is_some()) {
        return Err(ErrorCategory::Validation);
    }
    if matches!(mode, UsageMode::GatewayFinal) {
        usage.validated_usage()?;
    }
    *slot = Some(usage);
    Ok(())
}

/// Recognized reasoning text counts as model activity. Metadata and usage do not.
pub fn has_model_content(frame: &model_access_contracts::inference::Frame) -> bool {
    serde_json::from_slice::<Chunk>(&frame.data).is_ok_and(|chunk| {
        chunk.choices.iter().any(|choice| {
            choice.finish_reason.as_deref() != Some("content_filter")
                && (choice
                    .delta
                    .content
                    .as_ref()
                    .is_some_and(|text| !text.is_empty())
                    || choice.delta.reasoning.text().is_some()
                    || choice.delta.tool_calls.iter().flatten().any(|call| {
                        call.function
                            .as_ref()
                            .and_then(|function| function.arguments.as_ref())
                            .is_some_and(|arguments| !arguments.is_empty())
                    }))
        })
    })
}

impl ReplyFragments {
    /// 将已通过校验的用量带到断流等失败结果中，供宿主按实际用量结算。
    fn preserve_usage(&self, error: ModelFailure) -> ModelFailure {
        if error.usage.is_some() {
            error
        } else {
            error.with_usage(self.usage.as_ref().and_then(|usage| usage.receipt().ok()))
        }
    }

    /// Accumulate response state while returning only deltas from this frame.
    fn accept(
        &mut self,
        mut choices: Vec<Choice>,
        usage: Option<Usage>,
        usage_mode: UsageMode,
        fixed_text_tools: bool,
    ) -> Result<Vec<OutputChunk>, ErrorCategory> {
        let mut chunks = Vec::new();
        if choices.is_empty() {
            if fixed_text_tools && usage.is_none() {
                return Err(ErrorCategory::Validation);
            }
            record_usage(
                &mut self.usage,
                usage,
                self.finish_reason.is_some(),
                usage_mode,
            )?;
            return Ok(chunks);
        }
        let tail = self.finish_reason.is_some();
        if choices.len() != 1
            || choices[0].index != 0
            || (tail && matches!(usage_mode, UsageMode::Strict))
        {
            return Err(ErrorCategory::Validation);
        }
        let snapshot = tail && usage.is_some();
        let choice = choices.pop().expect("one choice");
        let delta = choice.delta;
        if delta
            .role
            .as_deref()
            .is_some_and(|role| role != "assistant")
            || delta.function_call.is_some()
        {
            return Err(ErrorCategory::Validation);
        }
        if choice.finish_reason.as_deref().is_some_and(|reason| {
            !matches!(reason, "stop" | "tool_calls" | "length" | "content_filter")
        }) {
            return Err(ErrorCategory::Validation);
        }
        if !tail {
            self.finish_reason = choice.finish_reason;
        }
        record_usage(
            &mut self.usage,
            usage,
            self.finish_reason.is_some(),
            usage_mode,
        )?;
        if self.finish_reason.as_deref() == Some("content_filter")
            || (fixed_text_tools && self.finish_reason.as_deref() == Some("length"))
        {
            return Ok(chunks);
        }
        let calls = delta.tool_calls.unwrap_or_default();
        let has_text = delta.content.as_ref().is_some_and(|text| !text.is_empty());
        if fixed_text_tools {
            if !calls.is_empty()
                && (calls.len() != 1
                    || calls[0].index != 0
                    || has_text
                    || self.text.as_ref().is_some_and(|text| !text.is_empty()))
            {
                return Err(ErrorCategory::Validation);
            }
            if has_text
                && (!self.tools.is_empty() || self.finish_reason.as_deref() == Some("tool_calls"))
            {
                return Err(ErrorCategory::Validation);
            }
        }
        // Match the structured stream order when one upstream frame carries both fields.
        // 长度截断时，未闭合的推理标签仍属于推理内容，不能按正常结束校验。
        let finished = self
            .finish_reason
            .as_deref()
            .is_some_and(|reason| reason != "length");
        let (content, tagged) = self.tags.split(delta.content, finished)?;
        let native = if fixed_text_tools {
            None
        } else {
            delta.reasoning.text()
        };
        self.native_reasoning |= native.is_some();
        let reasoning = native.or_else(|| tagged.filter(|_| !self.native_reasoning));
        if let Some(text) = new_output(reasoning, snapshot, &self.reasoning) {
            self.reasoning.push_str(&text);
            chunks.push(OutputChunk::ReasoningDelta {
                block_index: *self
                    .reasoning_index
                    .get_or_insert(u32::from(self.text_index.is_some())),
                delta: ReasoningDelta::Thinking {
                    text,
                    signature: None,
                },
            });
        }
        if let Some(text) = new_output(content, snapshot, self.text.as_deref().unwrap_or_default())
        {
            let accumulated = self.text.get_or_insert_with(String::new);
            if fixed_text_tools {
                append(accumulated, &text, MAX_MODEL_TEXT_BYTES)?;
            } else {
                accumulated.push_str(&text);
            }
            if !text.is_empty() {
                chunks.push(OutputChunk::TextDelta {
                    block_index: *self
                        .text_index
                        .get_or_insert(u32::from(self.reasoning_index.is_some())),
                    text,
                });
            }
        }
        for tool in calls {
            let block_index = tool
                .index
                .checked_add(FIRST_TOOL_INDEX)
                .ok_or(ErrorCategory::Validation)?;
            let state = self.tools.entry(block_index).or_default();
            let repeated_header = tool.kind.is_some() && !state.kind.is_empty();
            if let Some(kind) = tool.kind {
                if kind != "function" {
                    return Err(ErrorCategory::Validation);
                }
                state.kind = kind;
            }
            let function = tool.function.unwrap_or_default();
            let partial_json = function.arguments.unwrap_or_default();
            let max_identifier = if fixed_text_tools {
                128
            } else {
                MAX_STREAM_BYTES
            };
            let max_arguments = if fixed_text_tools {
                MAX_TOOL_ARGUMENT_BYTES
            } else {
                MAX_STREAM_BYTES
            };
            let snapshot = repeated_header
                || tool
                    .id
                    .as_ref()
                    .is_some_and(|id| !id.is_empty() && id == &state.id)
                || function
                    .name
                    .as_ref()
                    .is_some_and(|name| !name.is_empty() && name == &state.name);
            let id = merge_identifier(&mut state.id, tool.id, snapshot, max_identifier)?;
            let name = merge_identifier(&mut state.name, function.name, snapshot, max_identifier)?;
            append(&mut state.arguments, &partial_json, max_arguments)?;
            if !fixed_text_tools && (id.is_some() || name.is_some() || !partial_json.is_empty()) {
                chunks.push(OutputChunk::ToolCallDelta {
                    block_index,
                    delta: ToolCallDelta {
                        id,
                        name,
                        partial_json,
                    },
                });
            }
        }
        Ok(chunks)
    }

    /// 校验完整工具参数和结束原因，生成内核一次调用的动作和用量。
    fn finish_text(
        self,
        enabled_tools: &[TextOperation],
    ) -> Result<core_contracts::ModelReply, ModelFailure> {
        let reason = self
            .finish_reason
            .as_deref()
            .ok_or_else(|| Truncation::MissingFinishReason.failure())?;
        let usage = self
            .usage
            .ok_or_else(|| protocol_failure(ErrorCategory::Validation))?;
        let calls = self
            .tools
            .into_values()
            .map(ToolFragments::into_wire)
            .collect();
        finalize(reason, self.text, Some(calls), usage, enabled_tools)
    }
}

// A usage tail may replay the whole output. Ordinary deltas can legitimately repeat.
fn new_output(text: Option<String>, snapshot: bool, previous: &str) -> Option<String> {
    let mut text = text?;
    if snapshot && !previous.is_empty() && text.starts_with(previous) {
        text.drain(..previous.len());
        if text.is_empty() {
            return None;
        }
    }
    Some(text)
}

impl ToolFragments {
    pub(super) fn into_wire(self) -> WireCall {
        WireCall::from_fragments(self.id, self.kind, self.name, self.arguments)
    }
}

/// Return only the newly appended bytes so replaying deltas reconstructs the final identifier.
/// An explicit repeated header or matching sibling identifies a snapshot, not a new suffix.
fn merge_identifier(
    current: &mut String,
    incoming: Option<String>,
    snapshot: bool,
    limit: usize,
) -> Result<Option<String>, ErrorCategory> {
    let Some(mut part) = incoming.filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if part.starts_with(current.as_str()) {
        part.drain(..current.len());
    } else if snapshot {
        return Err(ErrorCategory::Validation);
    }
    if part.is_empty() {
        return Ok(None);
    }
    append(current, &part, limit)?;
    Ok(Some(part))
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
