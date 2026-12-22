//! 发布本机模型及可派生的配置视图，每份视图保留原 Cordis 代次。

pub use model_access_contracts::services::ModelProviderService;

use crate::LoopbackModelProvider;
use agent_model_inference_support::reasoning_history::{self, History};
use cordis_plugin_sdk::{
    GenerationCancellation, InjectSpec, Plugin, PluginRunContext, ResourceError, Service,
};
use core_contracts::{CallContext, ErrorCategory};
use core_contracts::{
    KernelModelProvider, KernelModelRequest, ModelAdapter, ModelAdapterIdentity, ModelChunk,
    ModelChunkStream, ModelFailure, ModelRef, ModelReply, TextOperation, TextProviderIdentity,
};
use futures_util::{StreamExt, stream};
use http::HeaderValue;
use std::{convert::Infallible, sync::Arc};

pub struct LoopbackModelPlugin;

impl Plugin for LoopbackModelPlugin {
    type Config = LoopbackModelProvider;
    type Input = LoopbackModelProvider;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        LoopbackModelService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        provider: &Self::Input,
    ) -> Result<(), ResourceError> {
        context.provide(Arc::new(LoopbackModelService::for_generation(
            provider.clone(),
            context.cancellation(),
        )))?;
        Ok(())
    }
}

/// 允许叠加本轮工具与记忆指纹，调用入口始终保留发布代次。
#[derive(Clone)]
pub struct LoopbackModelService {
    provider: LoopbackModelProvider,
    history: Arc<History>,
    generation: GenerationCancellation,
}

impl Service for LoopbackModelService {
    const NAME: &'static str = "codeagent.model.loopback";
}

impl LoopbackModelService {
    pub fn for_generation(
        provider: LoopbackModelProvider,
        generation: GenerationCancellation,
    ) -> Self {
        Self {
            provider,
            history: Arc::default(),
            generation,
        }
    }
    pub fn is_active(&self) -> bool {
        !self.generation.is_cancelled()
    }

    /// 返回供推理调度使用的模型引用，由回环提供方 ID 和配置的模型 ID 组成。
    pub fn model_ref(&self) -> ModelRef {
        ModelRef {
            provider_id: Some(crate::PROVIDER_ID.into()),
            model_id: self.provider.model.clone(),
        }
    }

    pub fn with_text_tools(mut self, tools: Vec<TextOperation>) -> Self {
        self.provider = self.provider.with_text_tools(tools);
        self
    }

    pub fn with_dispatch_fingerprint(mut self, digest: Option<[u8; 32]>) -> Self {
        self.provider = self.provider.with_dispatch_fingerprint(digest);
        self
    }

    /// 健康探测和候选凭据验证不绑定 Turn，也不持有反向凭据解析器。
    pub fn probe_handle(&self) -> LoopbackModelProbe {
        let mut provider = self.provider.clone();
        provider.credentials = None;
        LoopbackModelProbe {
            provider,
            generation: self.generation.clone(),
        }
    }
}

impl ModelAdapter for LoopbackModelService {
    fn identity(&self) -> ModelAdapterIdentity {
        ModelAdapterIdentity {
            text: self.text_provider_identity(),
            approval: self.approval_provider_identity(),
            pins_dispatch_configuration: self.pins_dispatch_configuration(),
        }
    }

    fn is_active(&self) -> bool {
        Self::is_active(self)
    }

    fn stream_structured(
        &self,
        call: model_access_contracts::inference::AdapterCall,
        context: CallContext,
        remaining_tokens: u64,
    ) -> Result<model_access_contracts::inference::ChunkStream, ErrorCategory> {
        require_active(&self.generation)?;
        if call.tools.is_empty() {
            return Err(ErrorCategory::Validation);
        }
        let service = self.clone();
        Ok(Box::pin(async_stream::stream! {
            use model_access_contracts::inference::{Chunk, EncodeContext, TransportPreference, ContentBlock};
            let mut encode = EncodeContext {
                model: service.provider.model.clone(),
                capabilities: Default::default(), controls: Default::default(),
                max_output_tokens: u32::try_from(remaining_tokens).ok(),
            };
            encode.controls.transport = Some(if service.provider.streaming {
                TransportPreference::Stream
            } else {
                TransportPreference::NonStream
            });
            let replay = call.purpose == model_access_contracts::inference::CallPurpose::Primary
                && reasoning_history::enabled(&encode.model, || serde_json::Value::Null);
            let encoded = match agent_codec_openai_chat::OpenAiChatCodec::encode_with_history(
                &call, &encode, agent_codec_openai_chat::ChatThinking::Unspecified,
                |text| replay && service.history.contains(&context, text),
            ) {
                Ok(value) => value,
                Err(err) => {yield Chunk::Finish(Err(err));return;}
            };
            let bearer = match super::transport::within_call(&context, service.provider.request_bearer(&context)).await {
                Ok(value) if service.is_active() => value,
                Ok(_) => {yield Chunk::Finish(Err(ErrorCategory::Unavailable.into())); return;}
                Err(error) => {yield Chunk::Finish(Err(error.into())); return;}
            };
            let debug = agent_model_inference_support::RequestBodyDebug::capture(
                super::transport::CHAT_PATH,
                call.tools.iter().map(|tool| (tool.name.as_str(), tool.defer_loading.unwrap_or(false))),
            );
            let mut chunks = super::transport::structured(
                service.provider.address, bearer.as_ref(), encoded.body.into(), service.provider.streaming,
                encode.model, &context, debug,
            );
            while let Some(chunk) = chunks.next().await {
                if !service.is_active() {
                    yield Chunk::Finish(Err(ErrorCategory::Unavailable.into()));
                    return;
                }
                if let Chunk::BlockCompleted {block: ContentBlock::ToolUse {name,..}, ..} = &chunk
                    && !call.tools.iter().any(|tool| tool.name == *name) {
                    yield Chunk::Finish(Err(ErrorCategory::Validation.into()));
                    return;
                }
                if replay && let Chunk::Finish(Ok(reply)) = &chunk {
                    service.history.record(&context, &reply.content);
                }
                yield chunk;
            }
        }))
    }

    fn stream<'a>(
        &'a self,
        request: KernelModelRequest<'a>,
        context: CallContext,
    ) -> ModelChunkStream<'a> {
        let start = stream::once(async move {
            // A direct adapter caller can retain the stream before polling it.
            if let Err(error) = require_active(&self.generation) {
                return Box::pin(stream::iter([ModelChunk::Finish(Err(error.into()))]))
                    as ModelChunkStream<'a>;
            }
            self.provider.stream_chunks(request, context)
        });
        Box::pin(start.flatten())
    }
}

impl KernelModelProvider for LoopbackModelService {
    fn preflight(
        &self,
        request: &KernelModelRequest<'_>,
        context: &CallContext,
    ) -> Result<(), ErrorCategory> {
        require_active(&self.generation)?;
        self.provider.preflight(request, context)
    }

    fn text_provider_identity(&self) -> Option<TextProviderIdentity> {
        self.provider.text_provider_identity()
    }

    fn approval_provider_identity(&self) -> Option<TextProviderIdentity> {
        self.provider.approval_provider_identity()
    }

    fn pins_dispatch_configuration(&self) -> bool {
        self.provider.pins_dispatch_configuration()
    }

    async fn complete(
        &self,
        request: KernelModelRequest<'_>,
        context: CallContext,
    ) -> Result<ModelReply, ModelFailure> {
        require_active(&self.generation)?;
        self.provider.complete(request, context).await
    }
}

/// 只允许发送合成模型探针的代次句柄。
#[derive(Clone)]
pub struct LoopbackModelProbe {
    provider: LoopbackModelProvider,
    generation: GenerationCancellation,
}

impl LoopbackModelProbe {
    pub fn is_active(&self) -> bool {
        !self.generation.is_cancelled()
    }

    pub fn credential_scope(&self) -> [u8; 32] {
        self.provider.credential_scope()
    }

    pub async fn probe_bearer(&self, bearer: &HeaderValue) -> Result<(), ErrorCategory> {
        require_active(&self.generation)?;
        self.provider.probe_bearer(bearer).await
    }

    pub async fn probe_health(
        &self,
        active_bearer: Option<&HeaderValue>,
    ) -> Result<(), ErrorCategory> {
        require_active(&self.generation)?;
        self.provider.probe_health(active_bearer).await
    }
}

fn require_active(generation: &GenerationCancellation) -> Result<(), ErrorCategory> {
    if generation.is_cancelled() {
        return Err(ErrorCategory::Unavailable);
    }
    Ok(())
}

mod factory;
pub use factory::{Activation, Factory};
