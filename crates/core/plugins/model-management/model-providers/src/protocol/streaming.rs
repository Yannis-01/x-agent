//! Chat Completions SSE 只在终止标记和用量回执齐全后产生最终动作。

use super::{Usage, finalize, tools::WireCall};
use bytes::Bytes;
use core_contracts::{
    CallContext, ErrorCategory, ModelAction, ModelChunk, ModelChunkStream, ModelContentBlock,
    ModelFailure, ModelReply, ModelStreamHeader, TextOperation,
};
use futures_util::{StreamExt, stream};
use http_body_util::{BodyExt, Limited};
use hyper::body::{Body, Incoming};
use serde::{Deserialize, de::IgnoredAny};
use std::{error::Error, time::Instant};
use tool_execution_contracts::services::text_tool_name;

mod sse;

const MAX_TOOL_ARGUMENT_BYTES: usize = 512 * 1024;
const MAX_MODEL_TEXT_BYTES: usize = 1024 * 1024;
const CONTENT_BLOCK_INDEX: u32 = 0;

#[derive(Deserialize)]
struct Chunk {
    id: Option<String>,
    model: Option<String>,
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
    started: bool,
    text: Option<String>,
    tool: Option<Tool>,
    finish_reason: Option<String>,
    usage: Option<Usage>,
}

struct StreamingCompletion<'a, B> {
    body: B,
    unread: Bytes,
    decoder: sse::Decoder,
    completion: Completion,
    pending_text: Option<String>,
    enabled_tools: &'a [TextOperation],
    context: CallContext,
    usage_mode: UsageMode,
}

#[derive(Clone, Copy)]
pub(crate) enum UsageMode {
    Strict,
    GatewayFinal,
}

enum Progress {
    Start(ModelStreamHeader, Option<String>),
    Text(String),
    Done,
}

/// 两种传输共用同一规范流。完整块和终态使用同一份已校验的最终动作。
pub(crate) fn chunks<'a, B>(
    body: B,
    enabled_tools: &'a [TextOperation],
    context: CallContext,
    usage_mode: UsageMode,
) -> ModelChunkStream<'a>
where
    B: Body<Data = Bytes> + Send + Unpin + 'a,
    B::Error: Into<Box<dyn Error + Send + Sync>>,
{
    let state = StreamingCompletion {
        body,
        unread: Bytes::new(),
        decoder: sse::Decoder::default(),
        completion: Completion::default(),
        pending_text: None,
        enabled_tools,
        context,
        usage_mode,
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
                Err(error) => ([Some(ModelChunk::Finish(Err(error.into()))), None], None),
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

fn completed_block(reply: &ModelReply) -> ModelChunk {
    let block = match &reply.action {
        ModelAction::Final(text) => ModelContentBlock::Text { text: text.clone() },
        ModelAction::TextTool(call) => ModelContentBlock::ToolUse {
            id: call.call_id.clone(),
            name: text_tool_name(call.operation).into(),
            input: serde_json::json!({ "text": call.text }),
        },
    };
    ModelChunk::BlockCompleted {
        block_index: CONTENT_BLOCK_INDEX,
        block,
        validated_usage: Some(reply.usage),
    }
}

impl<B> StreamingCompletion<'_, B>
where
    B: Body<Data = Bytes> + Unpin,
    B::Error: Into<Box<dyn Error + Send + Sync>>,
{
    async fn advance(&mut self) -> Result<Progress, ErrorCategory> {
        loop {
            if self.context.is_cancelled() {
                return Err(ErrorCategory::Cancelled);
            }
            if Instant::now() >= self.context.deadline {
                return Err(ErrorCategory::Timeout);
            }
            if let Some(text) = self.pending_text.take() {
                return Ok(Progress::Text(text));
            }
            let progress = self.decoder.next(&mut self.unread, |value, error_event| {
                if error_event {
                    return Err(ErrorCategory::Unavailable);
                }
                if value == b"[DONE]" {
                    return Ok(Some(Progress::Done));
                }
                self.completion.accept(value, self.usage_mode)
            })?;
            if let Some(Some(event)) = progress {
                return Ok(event);
            }
            if !self.unread.is_empty() {
                continue;
            }
            let frame = crate::transport::within_call(&self.context, async {
                self.body
                    .frame()
                    .await
                    .transpose()
                    .map_err(|error| crate::transport::body_error(error.into()))
            })
            .await?;
            // 连接提前结束时，任何已见的正文或候选用量都不能结算。
            let frame = frame.ok_or(ErrorCategory::Unavailable)?;
            self.unread = frame.into_data().unwrap_or_default();
        }
    }
}

pub(crate) async fn consume(
    body: Limited<Incoming>,
    enabled_tools: &[TextOperation],
    context: &CallContext,
) -> Result<Result<ModelReply, ModelFailure>, ErrorCategory> {
    let mut output = chunks(body, enabled_tools, context.clone(), UsageMode::Strict);
    while let Some(chunk) = output.next().await {
        match chunk {
            ModelChunk::TextDelta { text, .. } => context.emit_token(&text),
            ModelChunk::BlockStart(_) | ModelChunk::BlockCompleted { .. } => {}
            ModelChunk::Finish(result) => return Ok(result),
        }
    }
    Err(ErrorCategory::Unavailable)
}

impl Completion {
    fn accept(
        &mut self,
        value: &[u8],
        usage_mode: UsageMode,
    ) -> Result<Option<Progress>, ErrorCategory> {
        let chunk: Chunk = serde_json::from_slice(value).map_err(|_| ErrorCategory::Validation)?;
        if chunk.error.is_some() {
            return Err(ErrorCategory::Unavailable);
        }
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
        if let Some(usage) = chunk.usage {
            if self.finish_reason.is_none() {
                return Err(ErrorCategory::Validation);
            }
            if let Some(previous) = &self.usage {
                // 网关会在独立帧重复终态用量。核对规范化计数，保留一笔回执。
                if matches!(usage_mode, UsageMode::Strict)
                    || previous.receipt()? != usage.receipt()?
                {
                    return Err(ErrorCategory::Validation);
                }
            } else {
                self.usage = Some(usage);
            }
        }
        if std::mem::replace(&mut self.started, true) {
            return Ok(text.map(Progress::Text));
        }
        Ok(Some(Progress::Start(
            ModelStreamHeader {
                message_id: chunk.id,
                model_id: chunk.model,
            },
            text,
        )))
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

#[cfg(test)]
#[path = "../../tests/unit/protocol/streaming/tests.rs"]
mod tests;
