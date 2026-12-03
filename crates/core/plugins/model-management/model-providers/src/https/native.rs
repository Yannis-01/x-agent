//! Compatibility projection from gate B to a registered protocol codec.

use super::{
    ERROR_BODY_TIMEOUT, EVENT_STREAM, HttpsClient, HttpsModelProvider, JSON, MAX_ERROR_BYTES,
    ResponseFormat, gateway_endpoint, retry_after, transport,
};
use crate::protocol::{
    HttpsCodec, HttpsCodecRegistry, MAX_REQUEST_BYTES,
    streaming::{SseBody, SseEvent, SseTimers},
    tool_name,
};
use bytes::Bytes;
use core_contracts::{
    CallContext, ErrorCategory, KernelMessage, KernelModelRequest, ModelAction, ModelAdapter,
    ModelChunk, ModelChunkStream, ModelContentBlock, ModelFailure, ModelFailureDetail, ModelReply,
    ModelStreamHeader, TextOperation, TextToolCall, TextToolFeedback,
};
use futures_util::{StreamExt, stream};
use http::{HeaderValue, Method, Request, Uri, header};
use http_body_util::{Full, Limited};
use model_access_contracts::inference::{
    AdapterCall, AdapterMessage, AttemptFailure, BlockHeader, CallControls, CallFailure,
    CallMetadata, CallParams, CallPurpose, CancellationToken, Chunk, ContentBlock, DecodeContext,
    EncodeContext, EncodedRequest, FirstFrameClass, Frame, FrameStream, HttpMethod, MessageContent,
    ProtocolCodec, RawUpstreamError, RetryAdvice, Role, SendFailure, SystemBlock, TimerSet,
    ToolSchema, Transport, TransportFuture, TransportPreference,
};
use serde_json::{Value, json};
use std::{
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};

impl HttpsModelProvider {
    fn native_encode(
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
        if request.remaining_tokens != u64::MAX {
            call.params.max_tokens = Some(
                u32::try_from(request.remaining_tokens).map_err(|_| ErrorCategory::Validation)?,
            );
        }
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

    pub(super) fn native_preflight(
        &self,
        codec: &dyn ProtocolCodec,
        request: &KernelModelRequest<'_>,
        context: &CallContext,
        format: ResponseFormat,
    ) -> Result<(), ErrorCategory> {
        let encoded = self
            .native_encode(codec, request, context, format)
            .map_err(|failure| failure.category)?;
        native_request(&self.endpoint, &self.bearer, encoded).map(|_| ())
    }

    pub(super) fn native_stream<'a>(
        &'a self,
        codec: Arc<dyn ProtocolCodec>,
        request: KernelModelRequest<'a>,
        context: CallContext,
        format: ResponseFormat,
    ) -> ModelChunkStream<'a> {
        Box::pin(
            stream::once(async move {
                let source = self.start_native(codec, &request, context, format).await;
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

    async fn start_native(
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
            .native_encode(codec.as_ref(), request, &context, format)
            .map_err(CallFailure::into_kernel_failure)?;
        let streaming = encoded.streaming;
        let transport = Arc::new(NativeTransport {
            client: self.client.clone(),
            base: self.endpoint.clone(),
            bearer: self.bearer.clone(),
            context: context.clone(),
            profile: self.profile.clone(),
            codec: Arc::downgrade(&self.codec),
            codecs: self.codecs.clone(),
            sent: AtomicBool::new(false),
        });
        let timers = TimerSet {
            connect: super::CONNECT_TIMEOUT,
            first_token: Duration::from_secs(480),
            stream_idle: Duration::from_secs(480),
            end_to_end: context.deadline.saturating_duration_since(Instant::now()),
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
        Ok(Box::pin(stream::unfold(
            (decoded, tools, false),
            move |(mut decoded, tools, finished)| async move {
                if finished {
                    return None;
                }
                let chunk = loop {
                    match decoded.next().await {
                        Some(Ok(chunk)) => match kernel_chunk(chunk, &tools, status) {
                            Ok(Some(chunk)) => break chunk,
                            Ok(None) => continue,
                            Err(failure) => break ModelChunk::Finish(Err(failure)),
                        },
                        Some(Err(failure)) => {
                            break ModelChunk::Finish(Err(preserve_status(
                                failure.terminal,
                                status,
                            )));
                        }
                        None => {
                            break ModelChunk::Finish(Err(ModelFailure::from_detail(
                                ModelFailureDetail::Truncated,
                            )));
                        }
                    }
                };
                let finished = matches!(chunk, ModelChunk::Finish(_));
                Some((chunk, (decoded, tools, finished)))
            },
        )))
    }
}

fn kernel_chunk(
    chunk: Chunk,
    tools: &[TextOperation],
    status: Option<u16>,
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
                validated_usage: None,
            }
        }
        Chunk::Finish(finish) => ModelChunk::Finish(match finish {
            Err(failure) => Err(preserve_status(failure, status)),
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

fn map_send_failure(codec: &dyn ProtocolCodec, failure: SendFailure) -> ModelFailure {
    match failure {
        SendFailure::Raw(raw) => {
            let status = raw.status_code;
            preserve_status(codec.normalize_error(raw).terminal, status)
        }
        SendFailure::Normalized(failure) => failure.terminal.into_kernel_failure(),
    }
}

struct NativeTransport {
    client: HttpsClient,
    base: Uri,
    bearer: HeaderValue,
    context: CallContext,
    profile: Arc<str>,
    codec: Weak<HttpsCodec>,
    codecs: Option<HttpsCodecRegistry>,
    sent: AtomicBool,
}

impl Transport for NativeTransport {
    fn send<'a>(
        &'a self,
        encoded: EncodedRequest,
        timers: &'a TimerSet,
        signal: &'a CancellationToken,
    ) -> TransportFuture<'a> {
        Box::pin(async move {
            if signal.is_cancelled() || self.context.is_cancelled() {
                return Err(local_failure(ErrorCategory::Cancelled));
            }
            let current = self
                .codecs
                .as_ref()
                .and_then(|registry| registry.resolve(&self.profile));
            let codec_current =
                current.is_some_and(|codec| self.codec.ptr_eq(&Arc::downgrade(&codec)));
            if !codec_current
                || !self.context.model_route_still_current()
                || self.sent.swap(true, Ordering::AcqRel)
            {
                return Err(local_failure(ErrorCategory::Unavailable));
            }
            let streaming = encoded.streaming;
            let request =
                native_request(&self.base, &self.bearer, encoded).map_err(local_failure)?;
            let sse_timers = SseTimers::from_durations(timers.first_token, timers.stream_idle);
            let mut context = self.context.clone();
            if let Some(deadline) = Instant::now().checked_add(timers.end_to_end) {
                context.deadline = context.deadline.min(deadline);
            }
            let response = transport::within_call(&context, async {
                tokio::time::timeout_at(sse_timers.first_content, self.client.request(request))
                    .await
                    .map_err(|_| ErrorCategory::Timeout)?
                    .map_err(|error| super::connection_failure(&error))
            })
            .await
            .map_err(|failure| {
                SendFailure::Normalized(AttemptFailure {
                    terminal: failure.into(),
                    advice: RetryAdvice::default(),
                })
            })?;
            let status = response.status().as_u16();
            if !response.status().is_success() {
                if let Some(wait) = retry_after(response.headers(), SystemTime::now()) {
                    context.report_model_retry_after(wait);
                }
                let headers = response
                    .headers()
                    .iter()
                    .filter(|(name, _)| {
                        matches!(name.as_str(), "request-id" | "x-request-id" | "retry-after")
                            || name.as_str().starts_with("x-ratelimit-")
                    })
                    .filter_map(|(name, value)| {
                        Some((name.as_str().to_owned(), value.to_str().ok()?.to_owned()))
                    })
                    .collect();
                let body = transport::within_call(&context, async {
                    Ok::<_, ErrorCategory>(
                        tokio::time::timeout(
                            ERROR_BODY_TIMEOUT,
                            transport::read_bytes(Limited::new(
                                response.into_body(),
                                MAX_ERROR_BYTES,
                            )),
                        )
                        .await
                        .ok()
                        .and_then(Result::ok),
                    )
                })
                .await
                .map_err(local_failure)?;
                return Err(SendFailure::Raw(RawUpstreamError {
                    status_code: Some(status),
                    headers,
                    body: body.map(|body| body.to_vec()),
                    ..RawUpstreamError::default()
                }));
            }
            let body =
                transport::checked_body(response, if streaming { EVENT_STREAM } else { JSON })
                    .map_err(|category| local_response_failure(category, status))?;
            let frames = if streaming {
                let body = SseBody::new(body, sse_timers);
                Box::pin(stream::unfold(
                    Some((body, context)),
                    move |state| async move {
                        let (mut body, context) = state?;
                        match body
                            .next_named(&context, |data, event| {
                                Ok(SseEvent {
                                    value: Some(Frame {
                                        event: event.map(str::to_owned),
                                        data: data.to_owned(),
                                    }),
                                    has_content: true,
                                })
                            })
                            .await
                        {
                            Ok(Some(frame)) => Some((Ok(frame), Some((body, context)))),
                            Ok(None) => None,
                            Err(failure) => Some((Err(raw_stream_failure(failure, status)), None)),
                        }
                    },
                )) as _
            } else {
                Box::pin(stream::once(async move {
                    transport::within_call(&context, transport::read_bytes(body))
                        .await
                        .map(|data| Frame {
                            event: None,
                            data: data.to_vec(),
                        })
                        .map_err(|category| raw_stream_failure(category.into(), status))
                })) as _
            };
            Ok(FrameStream {
                status_code: Some(status),
                frames,
            })
        })
    }
}

fn raw_stream_failure(failure: ModelFailure, status: u16) -> RawUpstreamError {
    RawUpstreamError {
        status_code: Some(status),
        transport_error: Some(failure.public_code().to_owned()),
        ..RawUpstreamError::default()
    }
}

fn local_response_failure(category: ErrorCategory, status: u16) -> SendFailure {
    SendFailure::Normalized(AttemptFailure {
        terminal: super::protocol::protocol_failure(category)
            .with_upstream_status(status)
            .into(),
        advice: RetryAdvice::default(),
    })
}

fn local_failure(category: ErrorCategory) -> SendFailure {
    SendFailure::Normalized(AttemptFailure {
        terminal: category.into(),
        advice: RetryAdvice::default(),
    })
}

fn native_request(
    base: &Uri,
    bearer: &HeaderValue,
    encoded: EncodedRequest,
) -> Result<Request<Full<Bytes>>, ErrorCategory> {
    let path = encoded.endpoint.path.trim_start_matches('/');
    if path.is_empty()
        || !path.split('/').all(|segment| {
            !segment.is_empty()
                && !matches!(segment, "." | "..")
                && segment
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'_' | b'~'))
        })
    {
        return Err(ErrorCategory::Validation);
    }
    if encoded.body.len() > MAX_REQUEST_BYTES {
        return Err(ErrorCategory::ResourceExhausted);
    }
    let mut suffix = format!("/{path}");
    if let Some(query) = &encoded.endpoint.query {
        if query.contains('#') {
            return Err(ErrorCategory::Validation);
        }
        suffix.push('?');
        suffix.push_str(query);
    }
    let uri = gateway_endpoint(base, &suffix).map_err(|_| ErrorCategory::Validation)?;
    let method = match encoded.method {
        HttpMethod::Post => Method::POST,
        HttpMethod::Get => Method::GET,
        HttpMethod::Delete => Method::DELETE,
        _ => return Err(ErrorCategory::Validation),
    };
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, bearer.clone())
        .header(
            header::ACCEPT,
            if encoded.streaming {
                EVENT_STREAM
            } else {
                JSON
            },
        );
    for (name, value) in &encoded.headers {
        let name: http::HeaderName = name.parse().map_err(|_| ErrorCategory::Validation)?;
        if matches!(
            name.as_str(),
            "authorization"
                | "proxy-authorization"
                | "host"
                | "cookie"
                | "connection"
                | "proxy-connection"
                | "content-length"
                | "te"
                | "trailer"
                | "transfer-encoding"
                | "upgrade"
                | "accept"
        ) {
            return Err(ErrorCategory::Validation);
        }
        request = request.header(name, value);
    }
    request
        .body(Full::new(encoded.body.into()))
        .map_err(|_| ErrorCategory::Validation)
}
