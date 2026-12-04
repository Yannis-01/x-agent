//! 兼容已有 Agent Loop 的模型适配器接口，调用统一的 Codec + Transport。

use super::{HttpsModelProvider, ResponseFormat};
use crate::transport::{CONNECT_TIMEOUT, HttpTransport, model_request};
use core_contracts::{
    CallContext, ErrorCategory, KernelMessage, KernelModelRequest, ModelAction, ModelAdapter,
    ModelChunk, ModelChunkStream, ModelContentBlock, ModelFailure, ModelFailureDetail, ModelReply,
    ModelStreamHeader, ModelUsage, TextOperation, TextToolCall, TextToolFeedback,
};
use futures_util::{StreamExt, stream};
use model_access_contracts::inference::{
    AdapterCall, AdapterMessage, BlockHeader, CallControls, CallFailure, CallMetadata, CallParams,
    CallPurpose, Chunk, ContentBlock, DecodeContext, EncodeContext, EncodedRequest,
    FirstFrameClass, MessageContent, ProtocolCodec, Role, SendFailure, SystemBlock, TimerSet,
    ToolSchema, Transport, TransportPreference,
};
use serde_json::{Value, json};
use std::{
    sync::{Arc, atomic::AtomicBool},
    time::{Duration, Instant},
};
use tool_execution_contracts::services::text_tool_name as tool_name;

impl HttpsModelProvider {
    pub(super) fn encode_call(
        &self,
        codec: &dyn ProtocolCodec,
        request: &KernelModelRequest<'_>,
        context: &CallContext,
        format: ResponseFormat,
    ) -> Result<EncodedRequest, CallFailure> {
        let mut call = AdapterCall {
            messages: Vec::new(),
            system: Vec::new(),
            tools: self
                .tools
                .iter()
                .map(|operation| {
                    let definition = self.tool_catalog.definition(*operation);
                    ToolSchema {
                        name: definition.name.to_owned(),
                        description: Some(definition.description.to_owned()),
                        input_schema: self.tool_catalog.input_schema().clone(),
                        cache_control: None,
                        allowed_callers: None,
                        defer_loading: None,
                        eager_input_streaming: None,
                        strict: Some(true),
                    }
                })
                .collect(),
            params: CallParams::default(),
            metadata: CallMetadata::default(),
            purpose: CallPurpose::Primary,
            budget: None,
            task_budget: None,
            signal: context.cancellation_token.clone(),
        };
        let wire = self.wire_controls(request.remaining_tokens)?;
        call.params.temperature = wire.temperature;
        call.params.top_p = wire.top_p;
        call.params.max_tokens = wire
            .output_tokens
            .map(u32::try_from)
            .transpose()
            .map_err(|_| ErrorCategory::Validation)?;
        for message in request.messages {
            match message {
                KernelMessage::System(text) => {
                    // Gate A has a leading system field, so preserve ordering or fail.
                    if !call.messages.is_empty() {
                        return Err(ErrorCategory::Validation.into());
                    }
                    call.system.push(SystemBlock {
                        text: text.clone(),
                        cache_control: None,
                    });
                }
                KernelMessage::User(text) | KernelMessage::RetrievedContext(text) => {
                    call.messages.push(AdapterMessage {
                        role: Role::User,
                        content: MessageContent::Text(text.clone()),
                    });
                }
                KernelMessage::Assistant(text) => call.messages.push(AdapterMessage {
                    role: Role::Assistant,
                    content: MessageContent::Text(text.clone()),
                }),
                KernelMessage::ToolCall(tool) => call.messages.push(AdapterMessage {
                    role: Role::Assistant,
                    content: MessageContent::Blocks(vec![ContentBlock::ToolUse {
                        id: tool.call_id.clone(),
                        name: tool_name(tool.operation).to_owned(),
                        input: json!({ "text": tool.text }),
                        caller: None,
                        cache_control: None,
                    }]),
                }),
                KernelMessage::ToolResult { call_id, feedback } => {
                    let (text, is_error) = match feedback {
                        TextToolFeedback::Completed(text) => (text.clone(), false),
                        TextToolFeedback::Denied => ("Tool request denied.".to_owned(), true),
                    };
                    call.messages.push(AdapterMessage {
                        role: Role::User,
                        content: MessageContent::Blocks(vec![ContentBlock::ToolResult {
                            tool_use_id: call_id.clone(),
                            content: Some(MessageContent::Text(text)),
                            is_error: Some(is_error),
                            cache_control: None,
                        }]),
                    });
                }
            }
        }
        let mut controls = CallControls::default();
        use model_access_contracts::inference::{EffortValue, ThinkingConfig};
        controls.max_output_tokens_override =
            call.params.max_tokens.filter(|_| wire.modern_chat_budget);
        controls.thinking = wire.enable_thinking.map(|enabled| {
            if enabled {
                ThinkingConfig::Adaptive
            } else {
                ThinkingConfig::Disabled
            }
        });
        controls.effort_value = wire.reasoning_effort.map(EffortValue);
        controls.transport = match format {
            ResponseFormat::Json => TransportPreference::NonStream,
            ResponseFormat::EventStream => TransportPreference::Stream,
        };
        codec.encode(
            &call,
            &EncodeContext {
                model: self.model.clone(),
                capabilities: Arc::new(self.model_capabilities()),
                controls,
            },
        )
    }

    pub(super) fn preflight_call(
        &self,
        codec: &dyn ProtocolCodec,
        request: &KernelModelRequest<'_>,
        context: &CallContext,
        format: ResponseFormat,
    ) -> Result<(), ErrorCategory> {
        let encoded = self
            .encode_call(codec, request, context, format)
            .map_err(|failure| failure.category)?;
        model_request(
            self.base.as_ref(),
            &self.endpoint,
            &self.bearer,
            &self.request_options,
            encoded,
        )
        .map(|_| ())
    }

    pub(super) fn stream_call<'a>(
        &'a self,
        codec: Arc<dyn ProtocolCodec>,
        request: KernelModelRequest<'a>,
        context: CallContext,
        format: ResponseFormat,
    ) -> ModelChunkStream<'a> {
        Box::pin(
            stream::once(async move {
                let source = self.open_stream(codec, &request, context, format).await;
                match source {
                    Ok(stream) => stream,
                    Err(failure) => {
                        Box::pin(stream::once(async { ModelChunk::Finish(Err(failure)) }))
                    }
                }
            })
            .flatten(),
        )
    }

    async fn open_stream(
        &self,
        codec: Arc<dyn ProtocolCodec>,
        request: &KernelModelRequest<'_>,
        context: CallContext,
        format: ResponseFormat,
    ) -> Result<ModelChunkStream<'static>, ModelFailure> {
        if !self.is_active() {
            return Err(ErrorCategory::Unavailable.into());
        }
        let encoded = self
            .encode_call(codec.as_ref(), request, &context, format)
            .map_err(CallFailure::into_kernel_failure)?;
        let streaming = encoded.streaming;
        let active = {
            let codec = Arc::downgrade(&self.codec);
            let codecs = self.codecs.clone();
            let profile = self.profile.clone();
            Arc::new(move || {
                codecs.as_ref().is_none_or(|registry| {
                    registry
                        .resolve(&profile)
                        .is_some_and(|current| codec.ptr_eq(&Arc::downgrade(&current)))
                })
            })
        };
        let transport = Arc::new(HttpTransport {
            client: self.client.clone(),
            base: self.base.clone(),
            endpoint: self.endpoint.clone(),
            bearer: self.bearer.clone(),
            request_options: self.request_options.clone(),
            context: context.clone(),
            model: self.model.clone(),
            active,
            require_current_route: self.codec.builtin.is_none(),
            has_model_content: self.codec.has_model_content,
            sent: AtomicBool::new(false),
        });
        let timers = TimerSet {
            connect: CONNECT_TIMEOUT,
            first_token: Duration::from_secs(480),
            stream_idle: Duration::from_secs(480),
            end_to_end: CONNECT_TIMEOUT
                .min(context.deadline.saturating_duration_since(Instant::now())),
        };
        let signal = context.cancellation_token.clone();
        let mut frames = transport
            .send(encoded, &timers, &signal)
            .await
            .map_err(|error| map_send_failure(codec.as_ref(), error))?;
        let status = frames.status_code;
        if let Some(first) = frames.frames.next().await {
            match first {
                Ok(frame) => {
                    if let FirstFrameClass::Failure(failure) = codec.classify_first_frame(&frame) {
                        return Err(preserve_status(failure.terminal, status));
                    }
                    frames.frames =
                        Box::pin(stream::once(async { Ok(frame) }).chain(frames.frames));
                }
                Err(raw) => {
                    return Err(preserve_status(codec.normalize_error(raw).terminal, status));
                }
            }
        }
        let decode = DecodeContext {
            streaming,
            capabilities: Arc::new(self.model_capabilities()),
            header: BlockHeader {
                attempt_id: 0,
                model_request_id: None,
                generation: None,
                resolved_model_id: self.model.clone(),
                resolved_model_name: None,
                logical_model_id: None,
                logical_model_name: None,
            },
            signal,
            transport,
        };
        let decoded = codec.decode(frames, &decode);
        let tools = self.tools.clone();
        let builtin = self.codec.builtin.is_some();
        Ok(Box::pin(stream::unfold(
            (decoded, tools, None, false),
            move |(mut decoded, tools, mut usage, finished)| async move {
                if finished {
                    return None;
                }
                let chunk = loop {
                    match decoded.next().await {
                        Some(Ok(Chunk::Usage(receipt))) => usage = Some(receipt),
                        Some(Ok(chunk)) => match kernel_chunk(chunk, &tools, status, usage) {
                            Ok(Some(chunk)) => break chunk,
                            Ok(None) => continue,
                            Err(mut failure) => {
                                if builtin {
                                    failure =
                                        model_inference_support::protocol_failure(failure.category);
                                }
                                break ModelChunk::Finish(Err(decoded_failure(
                                    failure, status, usage,
                                )));
                            }
                        },
                        Some(Err(failure)) => {
                            break ModelChunk::Finish(Err(decoded_failure(
                                failure.terminal.into_kernel_failure(),
                                status,
                                usage,
                            )));
                        }
                        None => {
                            break ModelChunk::Finish(Err(decoded_failure(
                                ModelFailure::from_detail(ModelFailureDetail::Truncated),
                                status,
                                usage,
                            )));
                        }
                    }
                };
                let finished = matches!(chunk, ModelChunk::Finish(_));
                Some((chunk, (decoded, tools, usage, finished)))
            },
        )))
    }
}

fn kernel_chunk(
    chunk: Chunk,
    tools: &[TextOperation],
    status: Option<u16>,
    usage: Option<ModelUsage>,
) -> Result<Option<ModelChunk>, ModelFailure> {
    Ok(Some(match chunk {
        Chunk::BlockStart(header) => ModelChunk::BlockStart(ModelStreamHeader {
            message_id: header.model_request_id,
            model_id: Some(header.resolved_model_id),
        }),
        Chunk::TextDelta { block_index, text } => ModelChunk::TextDelta { block_index, text },
        Chunk::BlockCompleted { block_index, block } => {
            let block = match block {
                ContentBlock::Text { text, .. } => ModelContentBlock::Text { text },
                ContentBlock::ToolUse {
                    id, name, input, ..
                } => {
                    validate_tool(&id, &name, &input, tools)?;
                    ModelContentBlock::ToolUse { id, name, input }
                }
                _ => return Ok(None),
            };
            ModelChunk::BlockCompleted {
                block_index,
                block,
                validated_usage: usage,
            }
        }
        Chunk::Finish(finish) => ModelChunk::Finish(match finish {
            Err(failure) => Err(decoded_failure(
                failure.into_kernel_failure(),
                status,
                usage,
            )),
            Ok(reply) => {
                let mut text = String::new();
                let mut tool = None;
                for block in reply.content {
                    match block {
                        ContentBlock::Text { text: content, .. } => text.push_str(&content),
                        ContentBlock::ToolUse {
                            id, name, input, ..
                        } if tool.is_none() => {
                            tool = Some(validate_tool(&id, &name, &input, tools)?);
                        }
                        ContentBlock::ToolUse { .. } => {
                            return Err(ErrorCategory::Validation.into());
                        }
                        _ => {}
                    }
                }
                Ok(ModelReply {
                    action: tool.map_or(ModelAction::Final(text), ModelAction::TextTool),
                    usage: reply.usage,
                })
            }
        }),
        _ => return Ok(None),
    }))
}

fn validate_tool(
    id: &str,
    name: &str,
    input: &Value,
    tools: &[TextOperation],
) -> Result<TextToolCall, ModelFailure> {
    let Some(operation) = tools.iter().copied().find(|op| tool_name(*op) == name) else {
        return Err(ErrorCategory::Validation.into());
    };
    let text = input
        .as_object()
        .filter(|fields| fields.len() == 1)
        .and_then(|fields| fields.get("text"))
        .and_then(Value::as_str);
    if id.is_empty() || id.len() > 128 || !id.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Err(ErrorCategory::Validation.into());
    }
    Ok(TextToolCall {
        call_id: id.to_owned(),
        operation,
        text: text.ok_or(ErrorCategory::Validation)?.to_owned(),
    })
}

fn preserve_status(mut failure: CallFailure, status: Option<u16>) -> ModelFailure {
    failure.status_code = failure.status_code.or(status);
    failure.into_kernel_failure()
}

fn decoded_failure(
    mut failure: ModelFailure,
    status: Option<u16>,
    usage: Option<ModelUsage>,
) -> ModelFailure {
    if let (None, Some(status)) = (failure.upstream_status(), status) {
        failure = failure.with_upstream_status(status);
    }
    let known = failure.usage.or(usage);
    failure.with_usage(known)
}

fn map_send_failure(codec: &dyn ProtocolCodec, failure: SendFailure) -> ModelFailure {
    match failure {
        SendFailure::Raw(raw) => {
            let status = raw.status_code;
            preserve_status(codec.normalize_error(raw).terminal, status)
        }
        SendFailure::Normalized(failure) => failure.terminal.into_kernel_failure(),
    }
}
