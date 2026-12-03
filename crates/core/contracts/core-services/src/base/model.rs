//! 不携带 Provider 实现类型的公共模型服务槽。
use cordis_rs::{GenerationCancellation, Service};
use core_contracts::{
    CallContext, ErrorCategory, KernelModelProvider, KernelModelRequest, ModelAdapter,
    ModelAdapterIdentity, ModelChunk, ModelChunkStream, ModelFailure, ModelReply,
    TextProviderIdentity,
};
use futures_util::stream;
use std::{future::Future, pin::Pin, sync::Arc};

mod managed;
mod runtime;
pub use runtime::{
    AdapterHandle, AdapterRegistration, LlmRuntime, PreparedCall, ScopedAdapterHandle,
};

/// 目录和执行共用同一运行时服务，兼容既有宿主的服务引用。
pub type ModelCatalogService = LlmRuntime;

pub type ModelFuture<'a, E> = Pin<Box<dyn Future<Output = Result<ModelReply, E>> + Send + 'a>>;

pub trait ModelBackend: Send + Sync + 'static {
    fn is_active(&self) -> bool;
    fn preflight(
        &self,
        request: &KernelModelRequest<'_>,
        context: &CallContext,
    ) -> Result<(), ErrorCategory>;
    fn text_provider_identity(&self) -> Option<TextProviderIdentity>;
    fn approval_provider_identity(&self) -> Option<TextProviderIdentity>;
    fn pins_dispatch_configuration(&self) -> bool;
    fn complete<'a>(
        &'a self,
        request: KernelModelRequest<'a>,
        context: CallContext,
    ) -> ModelFuture<'a, ErrorCategory>;
    fn complete_measured<'a>(
        &'a self,
        request: KernelModelRequest<'a>,
        context: CallContext,
    ) -> ModelFuture<'a, ModelFailure>;
}

#[derive(Clone)]
pub struct ModelProviderService(Arc<dyn ModelBackend>);

impl ModelProviderService {
    pub fn new(backend: impl ModelBackend) -> Self {
        Self(Arc::new(backend))
    }

    /// 将宿主注入的 Provider 绑定到 Cordis 代次。
    pub fn managed<P: KernelModelProvider + 'static>(
        provider: Arc<P>,
        generation: GenerationCancellation,
    ) -> Self {
        Self::new(managed::ManagedModelProvider {
            provider,
            generation,
        })
    }

    pub fn is_active(&self) -> bool {
        self.0.is_active()
    }
}

impl ModelAdapter for ModelProviderService {
    fn identity(&self) -> ModelAdapterIdentity {
        ModelAdapterIdentity {
            text: self.0.text_provider_identity(),
            approval: self.0.approval_provider_identity(),
            pins_dispatch_configuration: self.0.pins_dispatch_configuration(),
        }
    }

    fn is_active(&self) -> bool {
        self.0.is_active()
    }

    fn preflight(
        &self,
        request: &KernelModelRequest<'_>,
        context: &CallContext,
    ) -> Result<(), ErrorCategory> {
        self.0.preflight(request, context)
    }

    fn stream<'a>(
        &'a self,
        request: KernelModelRequest<'a>,
        context: CallContext,
    ) -> ModelChunkStream<'a> {
        Box::pin(stream::once(async move {
            ModelChunk::Finish(self.0.complete_measured(request, context).await)
        }))
    }

    fn stream_unmeasured<'a>(
        &'a self,
        request: KernelModelRequest<'a>,
        context: CallContext,
    ) -> ModelChunkStream<'a> {
        Box::pin(stream::once(async move {
            ModelChunk::Finish(self.0.complete(request, context).await.map_err(Into::into))
        }))
    }
}
impl Service for ModelProviderService {
    const NAME: &'static str = "codeagent.model.provider";
}
impl KernelModelProvider for ModelProviderService {
    fn preflight(
        &self,
        request: &KernelModelRequest<'_>,
        context: &CallContext,
    ) -> Result<(), ErrorCategory> {
        self.0.preflight(request, context)
    }
    fn text_provider_identity(&self) -> Option<TextProviderIdentity> {
        self.0.text_provider_identity()
    }
    fn approval_provider_identity(&self) -> Option<TextProviderIdentity> {
        self.0.approval_provider_identity()
    }
    fn pins_dispatch_configuration(&self) -> bool {
        self.0.pins_dispatch_configuration()
    }
    async fn complete(
        &self,
        request: KernelModelRequest<'_>,
        context: CallContext,
    ) -> Result<ModelReply, ErrorCategory> {
        self.0.complete(request, context).await
    }
    async fn complete_measured(
        &self,
        request: KernelModelRequest<'_>,
        context: CallContext,
    ) -> Result<ModelReply, ModelFailure> {
        self.0.complete_measured(request, context).await
    }
}
