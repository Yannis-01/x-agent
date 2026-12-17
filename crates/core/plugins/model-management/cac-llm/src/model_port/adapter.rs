//! AgentKernel ModelPort 适配：包装 LlmRuntimeApi 的路由绑定、准备、
//! 一次性分发、流归一化与 Provider 物理重试。
//!
//! prepare 零出站：只经 LlmRuntimeApi::prepare_call 绑定路由并冻结请求，
//! 不触发任何模型分发。stream／complete 共享一次分发资格，重复分发返回
//! CallAlreadyDispatched；实际出站在传输唯一发送入口经 WireSendGate
//! 同步受理 before_send（见 wire_gate 模块）。
//!
//! 能力声明只反映真实能力：现有 Provider 没有服务端续传令牌契约，
//! continuation 恒为 Unsupported；RetrySafety 声明 BeforeExposureOnly
//! （Provider 物理重试只在未曝光且无可信用量时发生），实际发送仍须
//! 通过曝光、工具状态与屏障检查。

use agent_runtime_contracts::agent_kernel::{
    BeforeSendObserver, ContinuationCapability, ModelCapabilities, ModelCapabilityQuery,
    ModelChunk, ModelPort, ModelReply, PrepareModelCall, PreparedModelCall, RetrySafety,
};
use core_contracts::agent_kernel::{
    KernelError, KernelErrorCode, ModelBinding, ModelBlock, RunId, SegmentId,
};
use core_contracts::structured_model::ToolSchema;
use core_contracts::{CallContext, CancellationToken, SubjectId};
use futures_util::StreamExt;
use futures_util::future::BoxFuture;
use futures_util::stream::{self, BoxStream};
use model_access_contracts::inference::{
    AdapterCall, AdapterMessage, CallControls, CallMetadata, CallPurpose, Chunk, ContentBlock,
    CoreError, LlmRuntimeApi, MessageContent, ModelTargetOptions, PrepareCallOptions, PreparedCall,
    Role, SystemBlock,
};
use std::collections::BTreeMap;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

use super::digest::{MODEL_REQUEST_DOMAIN, domain_digest};
use super::evidence::{BeforeSendReceipt, ExposureEvidence};
use super::mapping::{map_block, map_call_failure, map_core_error, map_reply};
use super::wire_gate::WireSendGate;
use agent_runtime_contracts::agent_kernel::{
    AuditBodySampling, AuditPolicy, DeltaKind, EphemeralDelta, ModelCallDescriptor,
    ModelDispatchKind, PublicDeltaProjection,
};

/// 宿主提供的路由绑定接缝：按调用上下文解析授权后的 LlmRuntimeApi。
///
/// 正式 Turn 的接纳授权由 RunStore 屏障回执证明；本接缝不重复目录
/// 服务的调用方授权检查，生产绑定使用当前代次的模型目录。
pub trait ModelRuntimeBinder: Send + Sync + 'static {
    /// 绑定一次调用作用域的推理 API；绑定本身不产生出站。
    fn bind<'a>(
        &'a self,
        context: CallContext,
        target: ModelTargetOptions,
    ) -> Result<Box<dyn LlmRuntimeApi + 'a>, CoreError>;
}

/// 适配层配置（候选默认值，待契约冻结）。
#[derive(Clone, Debug)]
pub struct AdapterOptions {
    /// 单次逻辑分发的有界期限；PrepareModelCall 未携带期限时的硬上界。
    pub call_timeout: Duration,
    /// 每次调用的审计策略；任何取值均不省略摘要与 before_send。
    pub audit: AuditPolicy,
}

impl Default for AdapterOptions {
    fn default() -> Self {
        Self {
            call_timeout: Duration::from_secs(1800),
            audit: AuditPolicy {
                body_sampling: AuditBodySampling::Disabled,
            },
        }
    }
}

/// Host data frozen at model preparation, outside the product-neutral kernel.
#[derive(Default)]
pub struct ModelInputs {
    /// Tool definitions visible to the selected agent.
    pub tools: Vec<ToolSchema>,
    /// Product and agent instructions for this run.
    pub system: Vec<String>,
    /// Host identity for model hooks.
    pub metadata: CallMetadata,
    /// Explicit output limit selected by the host.
    pub max_output_tokens: Option<u32>,
}

/// Resolve immutable product inputs before creating the provider request.
pub type ModelInputsResolver = Arc<
    dyn for<'a> Fn(&'a PrepareModelCall) -> BoxFuture<'a, Result<ModelInputs, KernelError>>
        + Send
        + Sync,
>;

/// ModelPort 适配实现；发布为 agent_kernel.model_port.v1。
pub struct ModelPortAdapter {
    binder: Arc<dyn ModelRuntimeBinder>,
    options: AdapterOptions,
    inputs: Option<ModelInputsResolver>,
}

impl ModelPortAdapter {
    /// 以宿主绑定接缝和配置创建适配。
    pub fn new(binder: Arc<dyn ModelRuntimeBinder>, options: AdapterOptions) -> Self {
        Self {
            binder,
            options,
            inputs: None,
        }
    }

    /// Attach the host-owned catalog without coupling model providers to Tool Runtime.
    pub fn with_inputs(mut self, inputs: ModelInputsResolver) -> Self {
        self.inputs = Some(inputs);
        self
    }

    /// 与 trait prepare 相同的准备路径，返回具体类型以读取证据。
    pub fn prepare_observed(
        &self,
        request: PrepareModelCall,
        observer: Arc<dyn BeforeSendObserver>,
    ) -> BoxFuture<'_, Result<Arc<KernelPreparedCall>, KernelError>> {
        Box::pin(async move {
            validate_prepare(&request)?;
            let inputs = match &self.inputs {
                Some(resolve) => resolve(&request).await?,
                None => ModelInputs::default(),
            };
            let mut controls = CallControls::default();
            controls.max_output_tokens_override = inputs.max_output_tokens;
            let target = target_for(&request.binding);
            let context = self.call_context(&request);
            let api = self
                .binder
                .bind(context, target.clone())
                .map_err(map_core_error)?;
            // prepare_call 只绑定路由，不触发出站分发。
            let prepared = api
                .prepare_call(
                    Some(PrepareCallOptions {
                        target: Some(target),
                        controls: inputs.max_output_tokens.map(|_| controls.clone()),
                    }),
                    None,
                )
                .await
                .map_err(map_core_error)?;
            if prepared.model_info.model != request.binding.resolved {
                return Err(KernelError::new(
                    KernelErrorCode::BindingChanged,
                    "resolved model route drifted from the frozen binding",
                ));
            }
            let (call, projection) = freeze_call(&request, inputs, &controls)?;
            // 信封 schema_version 用 PrepareModelCall DTO 自带的 schema_version。
            let request_digest =
                domain_digest(MODEL_REQUEST_DOMAIN, request.schema_version, &projection)?;
            let descriptor = ModelCallDescriptor {
                model_request_id: request.model_request_id.clone(),
                attempt_id: request.attempt_id.clone(),
                request_digest,
                binding_digest: request.binding_digest.clone(),
                continuation: request.continuation.clone(),
            };
            let gate = WireSendGate::new(
                descriptor.clone(),
                observer,
                self.options.audit,
                request.binding.resolved.model_id.clone(),
                request.turn_id.clone(),
                request.run_id.clone(),
            );
            Ok(Arc::new(KernelPreparedCall {
                prepared,
                call,
                descriptor,
                gate,
                dispatched: AtomicBool::new(false),
                run_id: request.run_id.clone(),
            }))
        })
    }

    fn call_context(&self, request: &PrepareModelCall) -> CallContext {
        let mut context = CallContext::new(
            request.model_request_id.clone().into(),
            request.run_id.as_str().into(),
            // 溢出时收敛为立即到期（fail closed），不 panic。
            Instant::now()
                .checked_add(self.options.call_timeout)
                .unwrap_or_else(Instant::now),
            // 候选：PrepareModelCall 未携带主体标识，暂以 run_id 占位，
            // 待契约冻结后由 RunBinding.subject 提供。
            SubjectId::new(request.run_id.as_str()),
        );
        context.turn_id = Some(request.turn_id.clone());
        context.allow_background = false;
        context
    }
}

impl ModelPort for ModelPortAdapter {
    fn capabilities<'a>(
        &'a self,
        query: ModelCapabilityQuery,
    ) -> BoxFuture<'a, Result<ModelCapabilities, KernelError>> {
        Box::pin(async move {
            query.binding.validate()?;
            let target = target_for(&query.binding);
            let context = CallContext::new(
                "agent-kernel-capabilities".into(),
                "agent-kernel".into(),
                Instant::now()
                    .checked_add(self.options.call_timeout)
                    .unwrap_or_else(Instant::now),
                SubjectId::new("agent_kernel"),
            );
            let api = self
                .binder
                .bind(context, target.clone())
                .map_err(map_core_error)?;
            let window = api
                .model_context_window(Some(target))
                .await
                .map_err(map_core_error)?;
            Ok(ModelCapabilities {
                context_window: u64::from(window.context_window),
                max_input_tokens: window.max_input_tokens.map(u64::from),
                max_output_tokens: window.max_output_tokens.map(u64::from),
                // 现有 Provider 无真实服务端续传令牌契约；只声明真实能力。
                continuation: ContinuationCapability::Unsupported,
                retry_safety: RetrySafety::BeforeExposureOnly,
            })
        })
    }

    fn prepare<'a>(
        &'a self,
        request: PrepareModelCall,
        observer: Arc<dyn BeforeSendObserver>,
    ) -> BoxFuture<'a, Result<Arc<dyn PreparedModelCall>, KernelError>> {
        Box::pin(async move {
            let prepared = self.prepare_observed(request, observer).await?;
            Ok(prepared as Arc<dyn PreparedModelCall>)
        })
    }
}

/// 不可变准备对象：冻结请求语义，内部以原子状态保证一次性分发。
pub struct KernelPreparedCall {
    prepared: PreparedCall,
    call: AdapterCall,
    descriptor: ModelCallDescriptor,
    gate: WireSendGate,
    dispatched: AtomicBool,
    run_id: RunId,
}

impl std::fmt::Debug for KernelPreparedCall {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("KernelPreparedCall")
            .field("descriptor", &self.descriptor)
            .field("run_id", &self.run_id)
            .finish_non_exhaustive()
    }
}

impl KernelPreparedCall {
    /// 当前曝光证据（即时局部证据）。
    pub fn exposure_evidence(&self) -> ExposureEvidence {
        self.gate.exposure_evidence()
    }

    /// 已受理的物理发送回执。
    pub fn dispatch_receipts(&self) -> Vec<BeforeSendReceipt> {
        self.gate.dispatch_receipts()
    }

    fn take_dispatch(&self) -> Result<(), KernelError> {
        if self.dispatched.swap(true, Ordering::AcqRel) {
            let mut error = KernelError::new(
                KernelErrorCode::CallAlreadyDispatched,
                "prepared model call already dispatched",
            );
            error.run_id = Some(self.run_id.clone());
            return Err(error);
        }
        Ok(())
    }

    fn dispatch_call(&self, cancel: CancellationToken) -> AdapterCall {
        let mut call = self.call.clone();
        call.signal = cancel;
        call
    }
}

impl PreparedModelCall for KernelPreparedCall {
    fn descriptor(&self) -> ModelCallDescriptor {
        self.descriptor.clone()
    }

    fn stream<'a>(
        &'a self,
        cancel: CancellationToken,
    ) -> BoxStream<'a, Result<ModelChunk, KernelError>> {
        if let Err(error) = self.take_dispatch() {
            return Box::pin(stream::once(async move { Err(error) }));
        }
        if cancel.is_cancelled() {
            let error = cancelled_error(&self.run_id);
            return Box::pin(stream::once(async move { Err(error) }));
        }
        self.gate.set_dispatch_kind(ModelDispatchKind::Stream);
        let inner = self.prepared.stream(self.dispatch_call(cancel));
        let gate = self.gate.clone();
        let run_id = self.run_id.clone();
        let descriptor = self.descriptor.clone();
        Box::pin(async_stream::stream! {
            let mut inner = inner;
            let mut segments: BTreeMap<u32, u64> = BTreeMap::new();
            // 每次轮询都在收口作用域内：传输发送入口据此同步受理 before_send。
            loop {
                // Time out a stalled stream, not a long response that is still progressing.
                let next = tokio::time::timeout(Duration::from_secs(90), gate.scope(inner.next())).await;
                let chunk = match next {
                    Ok(Some(chunk)) => chunk,
                    Ok(None) => break,
                    Err(_) => {
                        tracing::warn!("Model stream stalled while waiting for the next chunk.");
                        yield Err(KernelError::new(KernelErrorCode::DeadlineExceeded, "model stream idle timeout"));
                        return;
                    }
                };
                match chunk {
                    Chunk::TextDelta { block_index, text } => {
                        if !text.is_empty() {
                            gate.mark_body_exposed();
                        }
                        yield Ok(ModelChunk::Delta(ephemeral_delta(
                            &gate, &run_id, &descriptor, block_index,
                            DeltaKind::Text, serde_json::json!({ "text": text }), &mut segments,
                        )));
                    }
                    Chunk::ReasoningDelta { block_index, delta } => {
                        let text = match delta {
                            model_access_contracts::inference::ReasoningDelta::Thinking { text, .. } => text,
                        };
                        if !text.is_empty() {
                            gate.mark_body_exposed();
                        }
                        yield Ok(ModelChunk::Delta(ephemeral_delta(
                            &gate, &run_id, &descriptor, block_index,
                            DeltaKind::Reasoning, serde_json::json!({ "text": text }), &mut segments,
                        )));
                    }
                    Chunk::ToolCallDelta { block_index, delta: tool } => {
                        if !tool.partial_json.is_empty() {
                            gate.mark_body_exposed();
                        }
                        yield Ok(ModelChunk::Delta(ephemeral_delta(
                            &gate, &run_id, &descriptor, block_index,
                            DeltaKind::ToolPreview,
                            serde_json::json!({ "partial_json": tool.partial_json }),
                            &mut segments,
                        )));
                    }
                    Chunk::BlockCompleted { block, .. } => {
                        gate.mark_body_exposed();
                        if let Some(block) = map_block(&block) {
                            yield Ok(ModelChunk::BlockCompleted(block));
                        }
                    }
                    Chunk::Usage(usage) => {
                        if usage.input_tokens > 0 || usage.output_tokens > 0 {
                            gate.mark_trusted_usage();
                        }
                    }
                    Chunk::Finish(Ok(reply)) => {
                        yield Ok(ModelChunk::Finish(map_reply(
                            reply,
                            &descriptor.model_request_id,
                            &descriptor.attempt_id,
                        )));
                        return;
                    }
                    Chunk::Finish(Err(failure)) => {
                        let error = map_call_failure(failure, Some(&run_id));
                        tracing::warn!(code = ?error.code, "Model stream ended with a provider error.");
                        yield Err(error);
                        return;
                    }
                    _ => {}
                }
            }
            yield Err(KernelError::new(
                KernelErrorCode::Internal,
                "model stream ended without a terminal reply",
            ));
        })
    }

    fn complete<'a>(
        &'a self,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<ModelReply, KernelError>> {
        Box::pin(async move {
            self.take_dispatch()?;
            if cancel.is_cancelled() {
                return Err(cancelled_error(&self.run_id));
            }
            self.gate.set_dispatch_kind(ModelDispatchKind::Complete);
            // complete 与 stream 共用同一收口作用域，不得另开旁路。
            let result = self
                .gate
                .scope(self.prepared.complete(self.dispatch_call(cancel)))
                .await;
            result
                .map(|reply| {
                    // complete 内部消费增量；终态交付即可信曝光与用量。
                    if reply.usage.input_tokens > 0 || reply.usage.output_tokens > 0 {
                        self.gate.mark_trusted_usage();
                    }
                    if !reply.content.is_empty() {
                        self.gate.mark_body_exposed();
                    }
                    map_reply(
                        reply,
                        &self.descriptor.model_request_id,
                        &self.descriptor.attempt_id,
                    )
                })
                .map_err(|failure| map_call_failure(failure, Some(&self.run_id)))
        })
    }
}

fn ephemeral_delta(
    gate: &WireSendGate,
    run_id: &RunId,
    descriptor: &ModelCallDescriptor,
    block_index: u32,
    kind: DeltaKind,
    content: serde_json::Value,
    segments: &mut BTreeMap<u32, u64>,
) -> EphemeralDelta {
    let seq = segments.entry(block_index).or_insert(0);
    *seq = seq.saturating_add(1);
    EphemeralDelta {
        run_id: run_id.clone(),
        attempt_id: gate.last_attempt_id(),
        segment_id: SegmentId::new(format!("{}-b{block_index}", descriptor.model_request_id)),
        segment_seq: *seq,
        kind,
        payload: PublicDeltaProjection { content },
    }
}

fn cancelled_error(run_id: &RunId) -> KernelError {
    let mut error = KernelError::new(
        KernelErrorCode::Cancelled,
        "model call cancelled before dispatch",
    );
    error.run_id = Some(run_id.clone());
    error
}

fn target_for(binding: &ModelBinding) -> ModelTargetOptions {
    ModelTargetOptions {
        route: binding.resolved.provider_id.clone(),
        model_id: Some(binding.resolved.model_id.clone()),
    }
}

fn validate_prepare(request: &PrepareModelCall) -> Result<(), KernelError> {
    if request.schema_version != 1 {
        return Err(KernelError::new(
            KernelErrorCode::SchemaUnsupported,
            "unsupported PrepareModelCall schema_version",
        ));
    }
    for id in [
        request.turn_id.as_str(),
        request.run_id.as_str(),
        request.attempt_id.as_str(),
        request.model_request_id.as_str(),
    ] {
        core_contracts::agent_kernel::validate_kernel_id(id)?;
    }
    request.binding.validate()?;
    request.binding_digest.validate()?;
    if request.barrier.turn_id != request.turn_id || request.barrier.run_id != request.run_id {
        return Err(KernelError::new(
            KernelErrorCode::BarrierUnsatisfied,
            "barrier receipt does not belong to this Turn/Run",
        ));
    }
    if request.continuation.is_some() {
        // 能力声明 Unsupported：不得接受无法核对的服务端续传。
        return Err(KernelError::new(
            KernelErrorCode::Unavailable,
            "server-side continuation is not supported by the model runtime",
        ));
    }
    if request.context.messages.is_empty() {
        return Err(KernelError::new(
            KernelErrorCode::InvalidInput,
            "assembled context must contain at least one message",
        ));
    }
    Ok(())
}

/// 把已装配上下文冻结为 AdapterCall 与语义投影（prepare 零出站）。
fn freeze_call(
    request: &PrepareModelCall,
    inputs: ModelInputs,
    controls: &CallControls,
) -> Result<(AdapterCall, serde_json::Value), KernelError> {
    let mut system: Vec<_> = inputs
        .system
        .into_iter()
        .map(|text| SystemBlock {
            text,
            cache_control: None,
        })
        .collect();
    let mut messages = Vec::new();
    let mut projected_messages = Vec::new();
    for message in &request.context.messages {
        let blocks = project_blocks(&message.content)?;
        match message.role.as_str() {
            "system" => {
                if !messages.is_empty() {
                    return Err(KernelError::new(
                        KernelErrorCode::InvalidInput,
                        "system messages must precede conversation messages",
                    ));
                }
                for block in &message.content {
                    if let ModelBlock::Text(text) = block {
                        system.push(SystemBlock {
                            text: text.clone(),
                            cache_control: None,
                        });
                    }
                }
            }
            "assistant" => {
                messages.push(AdapterMessage {
                    role: Role::Assistant,
                    content: MessageContent::Blocks(blocks),
                });
                projected_messages.push(serde_json::json!({
                    "role": "assistant",
                    "blocks": project_blocks_json(&message.content),
                }));
            }
            // Tool results are user-side blocks correlated with the assistant call.
            _ => {
                messages.push(AdapterMessage {
                    role: Role::User,
                    content: MessageContent::Blocks(blocks),
                });
                projected_messages.push(serde_json::json!({
                    "role": "user",
                    "blocks": project_blocks_json(&message.content),
                }));
            }
        }
    }
    let mut metadata = inputs.metadata;
    metadata.trace_id = Some(request.run_id.as_str().to_owned());
    let call = AdapterCall {
        messages,
        system,
        tools: inputs.tools,
        metadata,
        purpose: CallPurpose::Primary,
        budget: None,
        task_budget: None,
        signal: CancellationToken::new(),
    };
    let projection = serde_json::json!({
        "schema_version": request.schema_version,
        "model": request.binding.resolved,
        "system": call.system.iter().map(|block| block.text.clone()).collect::<Vec<_>>(),
        "messages": projected_messages,
        "tools": call.tools.iter().map(|tool| serde_json::json!({
            "name": tool.name, "description": tool.description, "input_schema": tool.input_schema,
        })).collect::<Vec<_>>(),
        "controls": serde_json::to_value(controls).map_err(|_| {
            KernelError::new(KernelErrorCode::Internal, "control projection failed")
        })?,
    });
    Ok((call, projection))
}

fn project_blocks(blocks: &[ModelBlock]) -> Result<Vec<ContentBlock>, KernelError> {
    blocks
        .iter()
        .map(|block| match block {
            ModelBlock::Text(text) => Ok(ContentBlock::Text {
                text: text.clone(),
                citations: None,
                cache_control: None,
            }),
            ModelBlock::Reasoning(text) => Ok(ContentBlock::Thinking {
                thinking: text.clone(),
                signature: None,
            }),
            ModelBlock::Content(content) => content_block_from_value(content),
        })
        .collect()
}

fn message_content_from_value(value: &serde_json::Value) -> Option<MessageContent> {
    if let Some(text) = value.as_str() {
        return Some(MessageContent::Text(text.to_owned()));
    }
    let blocks = value
        .as_array()?
        .iter()
        .map(|block| {
            content_block_from_value(&core_contracts::agent_kernel::ModelContent {
                kind: String::new(),
                payload: block.clone(),
                text: None,
            })
            .ok()
        })
        .collect::<Option<Vec<_>>>()?;
    Some(MessageContent::Blocks(blocks))
}

/// 宿主内容块 → provider 内容块。`payload` 是 [`ContentBlock`] 的 JSON 形态，
/// 由宿主上下文组装方生成；本函数是唯一的还原点。
fn content_block_from_value(
    content: &core_contracts::agent_kernel::ModelContent,
) -> Result<ContentBlock, KernelError> {
    let invalid = || {
        KernelError::new(
            KernelErrorCode::ContextContractViolation,
            "host content block is not a provider block",
        )
    };
    let object = content.payload.as_object().ok_or_else(invalid)?;
    let Some(kind) = object.get("type").and_then(|value| value.as_str()) else {
        return Err(invalid());
    };
    let field = |name: &str| object.get(name).cloned().unwrap_or(serde_json::Value::Null);
    match kind {
        "text" => Ok(ContentBlock::Text {
            text: field("text").as_str().unwrap_or_default().to_owned(),
            citations: object.get("citations").cloned(),
            cache_control: None,
        }),
        "image" => {
            let source = field("source");
            let source = if let Some(url) = source.get("url").and_then(|value| value.as_str()) {
                core_contracts::structured_model::ImageSource::Url {
                    url: url.to_owned(),
                }
            } else {
                let (Some(data), Some(media_type)) = (
                    source.get("data").and_then(|value| value.as_str()),
                    source.get("media_type").and_then(|value| value.as_str()),
                ) else {
                    return Err(invalid());
                };
                let media_type = match media_type {
                    "jpeg" => core_contracts::MediaType::Jpeg,
                    "png" => core_contracts::MediaType::Png,
                    other => core_contracts::MediaType::Other(other.to_owned()),
                };
                core_contracts::structured_model::ImageSource::Base64 {
                    data: data.to_owned(),
                    media_type,
                }
            };
            Ok(ContentBlock::Image {
                source,
                cache_control: None,
            })
        }
        "thinking" => Ok(ContentBlock::Thinking {
            thinking: field("thinking").as_str().unwrap_or_default().to_owned(),
            signature: object
                .get("signature")
                .and_then(|value| value.as_str())
                .map(str::to_owned),
        }),
        "redacted_thinking" => Ok(ContentBlock::RedactedThinking {
            data: field("data").as_str().unwrap_or_default().to_owned(),
        }),
        "tool_use" => Ok(ContentBlock::ToolUse {
            id: field("id").as_str().unwrap_or_default().to_owned(),
            name: field("name").as_str().unwrap_or_default().to_owned(),
            input: field("input"),
            caller: object.get("caller").cloned(),
            cache_control: None,
        }),
        "tool_result" => Ok(ContentBlock::ToolResult {
            tool_use_id: field("tool_use_id").as_str().unwrap_or_default().to_owned(),
            content: object
                .get("content")
                .filter(|value| !value.is_null())
                .map(|value| {
                    message_content_from_value(value)
                        .unwrap_or_else(|| MessageContent::Text(value.to_string()))
                }),
            is_error: object.get("is_error").and_then(|value| value.as_bool()),
            cache_control: None,
        }),
        "extension" => Ok(ContentBlock::Extension {
            block_type: field("block_type").as_str().unwrap_or_default().to_owned(),
            payload: field("payload"),
        }),
        _ => Err(invalid()),
    }
}

/// 绑定有序内容块，包括结构化内容的实际载荷。
fn project_blocks_json(blocks: &[ModelBlock]) -> Vec<serde_json::Value> {
    blocks
        .iter()
        .map(|block| match block {
            ModelBlock::Text(text) => serde_json::json!({ "kind": "text", "text": text }),
            ModelBlock::Reasoning(text) => serde_json::json!({ "kind": "reasoning", "text": text }),
            ModelBlock::Content(content) => serde_json::json!({
                "kind": "content",
                "content_kind": content.kind,
                "text": content.text.clone().unwrap_or_default(),
                "payload": content.payload,
            }),
        })
        .collect()
}

/// 生产绑定：当前代次的模型目录 + HTTPS 内建编解码器。
///
/// 使用 ScopedModelRuntime::for_catalog 直接绑定目录路由；内核 Run 的
/// 接纳授权由 RunStore 屏障证明，不经过目录服务的调用方授权检查。
pub struct CatalogModelBinder {
    catalog: Option<Arc<model_access_contracts::services::LlmRuntime>>,
    generation: cordis_plugin_sdk::GenerationCancellation,
}

impl CatalogModelBinder {
    /// 以可选目录服务快照和代次取消创建绑定。没有目录时拒绝调用。
    pub fn new(
        catalog: Option<Arc<model_access_contracts::services::LlmRuntime>>,
        generation: cordis_plugin_sdk::GenerationCancellation,
    ) -> Self {
        Self {
            catalog,
            generation,
        }
    }
}

impl ModelRuntimeBinder for CatalogModelBinder {
    fn bind<'a>(
        &'a self,
        context: CallContext,
        target: ModelTargetOptions,
    ) -> Result<Box<dyn LlmRuntimeApi + 'a>, CoreError> {
        if self.generation.is_cancelled() {
            return Err(CoreError::Unavailable {
                code: "MODEL_UNAVAILABLE",
            });
        }
        let catalog = self.catalog.as_deref().ok_or(CoreError::Unavailable {
            code: "MODEL_UNAVAILABLE",
        })?;
        let target = if target.model_id.as_deref() == Some("default") {
            let model = catalog.effective_default().ok_or(CoreError::Unavailable {
                code: "MODEL_UNAVAILABLE",
            })?;
            ModelTargetOptions {
                route: model.provider_id,
                model_id: Some(model.model_id),
            }
        } else {
            target
        };
        Ok(Box::new(
            crate::ScopedModelRuntime::for_catalog(
                catalog,
                None,
                None,
                context,
                crate::CodecRegistry::https_builtins(),
            )
            .with_fixed_target(target),
        ))
    }
}
