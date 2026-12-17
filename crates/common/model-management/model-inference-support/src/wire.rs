#[derive(Clone, Default)]
pub struct WireModelControls {
    pub temperature: Option<f64>,
    pub top_p: Option<f64>,
    /// Sequences that stop output when the upstream protocol supports them.
    pub stop: Option<Vec<String>>,
    pub output_tokens: Option<u64>,
    pub enable_thinking: Option<bool>,
    pub reasoning_effort: Option<String>,
    pub modern_chat_budget: bool,
}

use core_contracts::{
    ErrorCategory, KernelMessage, KernelModelRequest, ModelAction, ModelChunk, ModelChunkStream,
    ModelContentBlock, ModelFailure, ModelFailureDetail, TextOperation, TextToolCall,
    TextToolFeedback,
};
use futures_util::{Stream, StreamExt};
use model_access_contracts::inference::{
    AdapterCall, AdapterChunkStream, AttemptFailure, BlockHeader, Chunk, ContentBlock,
    ContentBlockType, EncodeContext, EncodedRequest, Endpoint, Frame, FrameStream, HttpMethod,
    MessageContent, ModelReply, RawUpstreamError, RetryAdvice, Role, StopReason, ThinkingConfig,
    TransportPreference,
};
use std::collections::BTreeSet;
use std::pin::Pin;
use tool_execution_contracts::services::{TEXT_OPERATIONS, text_tool_name};

pub type WireFrames<'a> = Pin<Box<dyn Stream<Item = Result<Frame, ModelFailure>> + Send + 'a>>;

/// The gate B integration exposes a fixed set of single-text tools.
pub struct WireCallInput {
    messages: Vec<KernelMessage>,
    pub tools: Vec<TextOperation>,
    pub streaming: bool,
    pub controls: WireModelControls,
}

impl WireCallInput {
    pub fn from_call(call: &AdapterCall, ctx: &EncodeContext) -> Result<Self, ErrorCategory> {
        let mut messages = Vec::new();
        for system in &call.system {
            messages.push(KernelMessage::System(system.text.clone()));
        }
        let tools: Vec<_> = call
            .tools
            .iter()
            .map(|tool| text_operation(&tool.name))
            .collect::<Result<_, _>>()?;
        for message in &call.messages {
            let text = |text: &str| match message.role {
                Role::User => Ok(KernelMessage::User(text.to_owned())),
                Role::Assistant => Ok(KernelMessage::Assistant(text.to_owned())),
                _ => Err(ErrorCategory::Validation),
            };
            match &message.content {
                MessageContent::Text(value) => messages.push(text(value)?),
                MessageContent::Blocks(blocks) => {
                    for block in blocks {
                        messages.push(match block {
                            ContentBlock::Text { text: value, .. } => text(value)?,
                            ContentBlock::ToolUse {
                                id, name, input, ..
                            } if message.role == Role::Assistant => {
                                let operation = text_operation(name)?;
                                let text = input
                                    .as_object()
                                    .filter(|fields| fields.len() == 1)
                                    .and_then(|fields| fields.get("text"))
                                    .and_then(serde_json::Value::as_str)
                                    .ok_or(ErrorCategory::Validation)?;
                                KernelMessage::ToolCall(TextToolCall {
                                    call_id: id.clone(),
                                    operation,
                                    text: text.to_owned(),
                                })
                            }
                            ContentBlock::ToolResult {
                                tool_use_id,
                                content,
                                ..
                            } if message.role == Role::User => {
                                let result = match content {
                                    Some(MessageContent::Text(value)) => value.clone(),
                                    None => String::new(),
                                    _ => return Err(ErrorCategory::Validation),
                                };
                                KernelMessage::ToolResult {
                                    call_id: tool_use_id.clone(),
                                    feedback: TextToolFeedback::Completed(result),
                                }
                            }
                            _ => return Err(ErrorCategory::Validation),
                        });
                    }
                }
            }
        }
        let controls = &ctx.controls;
        let output_tokens = ctx
            .max_output_tokens
            .or(controls.max_output_tokens_override)
            .map(u64::from);
        Ok(Self {
            messages,
            tools,
            streaming: controls.transport != Some(TransportPreference::NonStream),
            controls: WireModelControls {
                temperature: controls.temperature,
                top_p: controls.top_p,
                stop: controls.stop.clone(),
                output_tokens,
                enable_thinking: controls
                    .thinking
                    .as_ref()
                    .map(|thinking| *thinking != ThinkingConfig::Disabled),
                reasoning_effort: controls
                    .effort_value
                    .as_ref()
                    .map(|effort| effort.0.clone()),
                modern_chat_budget: controls.max_output_tokens_override.is_some(),
            },
        })
    }

    pub fn request(&self) -> KernelModelRequest<'_> {
        KernelModelRequest {
            messages: &self.messages,
            remaining_tokens: self.controls.output_tokens.unwrap_or(u64::MAX),
            remaining_cost_micros: 0,
        }
    }
}

fn text_operation(name: &str) -> Result<TextOperation, ErrorCategory> {
    TEXT_OPERATIONS
        .into_iter()
        .find(|operation| text_tool_name(*operation) == name)
        .ok_or(ErrorCategory::Validation)
}

pub fn json_post(path: &str, body: bytes::Bytes, streaming: bool) -> EncodedRequest {
    EncodedRequest {
        method: HttpMethod::Post,
        endpoint: Endpoint {
            path: path.to_owned(),
            query: None,
        },
        headers: vec![("content-type".into(), "application/json".into())],
        body: body.to_vec(),
        streaming,
        applied: Vec::new(),
        degraded: Vec::new(),
        queue_eligible: false,
    }
}

pub fn transport_failure(raw: RawUpstreamError) -> AttemptFailure {
    let status = raw.status_code;
    let timeout_stage = raw.timeout_stage;
    let failure = match raw.transport_error.as_deref() {
        Some("timeout") => ErrorCategory::Timeout.into(),
        Some("cancelled") => ErrorCategory::Cancelled.into(),
        Some("resource_exhausted") => ErrorCategory::ResourceExhausted.into(),
        Some("network") => ModelFailure::from_detail(ModelFailureDetail::Network),
        Some("truncated") => ModelFailure::from_detail(ModelFailureDetail::Truncated),
        Some("protocol") => ModelFailure::from_detail(ModelFailureDetail::Protocol),
        Some("unavailable") => ErrorCategory::Unavailable.into(),
        Some(_) => ErrorCategory::Internal.into(),
        None => status
            .and_then(|code| http::StatusCode::from_u16(code).ok())
            .map_or_else(
                || ErrorCategory::Unavailable.into(),
                |status| crate::normalize_http_failure(status, raw.body.as_deref()),
            ),
    };
    let failure = if let Some(diagnostics) = raw.diagnostics {
        failure.with_diagnostics(diagnostics)
    } else {
        failure
    };
    let mut terminal = model_access_contracts::inference::CallFailure::from(failure);
    terminal.status_code = terminal.status_code.or(status);
    AttemptFailure {
        terminal,
        advice: RetryAdvice {
            timeout_stage,
            ..RetryAdvice::default()
        },
    }
}

pub fn wire_frames(frames: FrameStream) -> WireFrames<'static> {
    Box::pin(frames.frames.map(|result| {
        result.map_err(|error| transport_failure(error).terminal.into_kernel_failure())
    }))
}

/// Converts the existing validated assembly to the ProtocolCodec contract.
pub fn project_chunks(
    chunks: ModelChunkStream<'static>,
    header: BlockHeader,
) -> AdapterChunkStream {
    Box::pin(
        futures_util::stream::unfold(
            (chunks, header, Vec::new(), None, BTreeSet::new()),
            |(mut chunks, header, mut blocks, mut usage, mut started_blocks)| async move {
                let mut output = Vec::with_capacity(3);
                match chunks.next().await? {
                    ModelChunk::Start(start) => {
                        let mut header = header.clone();
                        header.model_request_id = start.message_id.or(header.model_request_id);
                        header.resolved_model_id =
                            start.model_id.unwrap_or(header.resolved_model_id);
                        started_blocks.clear();
                        output.push(Chunk::Start(header));
                    }
                    ModelChunk::TextDelta { block_index, text } => {
                        if started_blocks.insert(block_index) {
                            output.push(Chunk::BlockStart {
                                block_index,
                                r#type: ContentBlockType::Text,
                            });
                        }
                        output.push(Chunk::TextDelta { block_index, text });
                    }
                    ModelChunk::BlockCompleted {
                        block_index,
                        block,
                        validated_usage,
                    } => {
                        if started_blocks.insert(block_index) {
                            output.push(Chunk::BlockStart {
                                block_index,
                                r#type: match &block {
                                    ModelContentBlock::Text { .. } => ContentBlockType::Text,
                                    ModelContentBlock::ToolUse { id, name, .. } => {
                                        ContentBlockType::ToolUse {
                                            id: Some(id.clone()),
                                            name: Some(name.clone()),
                                        }
                                    }
                                },
                            });
                        }
                        if let Some(receipt) = validated_usage
                            && usage != Some(receipt)
                        {
                            output.push(Chunk::Usage(receipt));
                            usage = Some(receipt);
                        }
                        let block = typed_block(block);
                        blocks.push(block.clone());
                        output.push(Chunk::BlockCompleted { block_index, block });
                    }
                    ModelChunk::Finish(result) => {
                        output.push(Chunk::Finish(
                            result
                                .map(|reply| {
                                    let finish = match reply.action {
                                        ModelAction::Final(_) => StopReason::EndTurn,
                                        ModelAction::TextTool(_) => StopReason::ToolUse,
                                    };
                                    ModelReply {
                                        message_id: header.message_id.clone(),
                                        content: std::mem::take(&mut blocks),
                                        usage: reply.usage,
                                        finish,
                                    }
                                })
                                .map_err(Into::into),
                        ));
                    }
                }
                Some((output, (chunks, header, blocks, usage, started_blocks)))
            },
        )
        .flat_map(|chunks| futures_util::stream::iter(chunks.into_iter().map(Ok))),
    )
}

fn typed_block(block: ModelContentBlock) -> ContentBlock {
    match block {
        ModelContentBlock::Text { text } => ContentBlock::Text {
            text,
            citations: None,
            cache_control: None,
        },
        ModelContentBlock::ToolUse { id, name, input } => ContentBlock::ToolUse {
            id,
            name,
            input,
            caller: None,
            cache_control: None,
        },
    }
}

pub fn missing_body() -> ModelFailure {
    crate::observation::Truncation::MissingBody.failure()
}

pub fn completed_block(reply: &core_contracts::ModelReply) -> ModelChunk {
    let block = match &reply.action {
        ModelAction::Final(text) => ModelContentBlock::Text { text: text.clone() },
        ModelAction::TextTool(call) => ModelContentBlock::ToolUse {
            id: call.call_id.clone(),
            name: text_tool_name(call.operation).into(),
            input: serde_json::json!({ "text": call.text }),
        },
    };
    ModelChunk::BlockCompleted {
        block_index: 0,
        block,
        validated_usage: Some(reply.usage),
    }
}
