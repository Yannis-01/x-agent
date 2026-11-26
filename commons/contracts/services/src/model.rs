//! 不携带 Provider 实现类型的公共模型服务槽。
use agent_contracts::{
    CallContext, ErrorCategory, KernelModelProvider, KernelModelRequest, ModelFailure, ModelReply,
    TextProviderIdentity,
};
use cordis_kernel::Service;
use std::{future::Future, pin::Pin, sync::Arc};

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
    pub fn is_active(&self) -> bool {
        self.0.is_active()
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
