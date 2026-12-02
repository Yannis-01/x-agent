//! 为宿主注入的模型端口绑定 Cordis 代次，保留 Provider 的身份和用量行为。

use super::{ModelBackend, ModelFuture};
use cordis_rs::GenerationCancellation;
use core_contracts::{
    CallContext, ErrorCategory, KernelModelProvider, KernelModelRequest, ModelFailure,
    TextProviderIdentity,
};
use std::sync::Arc;

pub(super) struct ManagedModelProvider<P> {
    pub(super) provider: Arc<P>,
    pub(super) generation: GenerationCancellation,
}

impl<P> ManagedModelProvider<P> {
    fn require_active(&self) -> Result<(), ErrorCategory> {
        if self.generation.is_cancelled() {
            return Err(ErrorCategory::Unavailable);
        }
        Ok(())
    }
}

impl<P: KernelModelProvider + 'static> ModelBackend for ManagedModelProvider<P> {
    fn is_active(&self) -> bool {
        !self.generation.is_cancelled()
    }

    fn preflight(
        &self,
        request: &KernelModelRequest<'_>,
        context: &CallContext,
    ) -> Result<(), ErrorCategory> {
        self.require_active()?;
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

    fn complete<'a>(
        &'a self,
        request: KernelModelRequest<'a>,
        context: CallContext,
    ) -> ModelFuture<'a, ErrorCategory> {
        Box::pin(async move {
            self.require_active()?;
            self.provider.complete(request, context).await
        })
    }

    fn complete_measured<'a>(
        &'a self,
        request: KernelModelRequest<'a>,
        context: CallContext,
    ) -> ModelFuture<'a, ModelFailure> {
        Box::pin(async move {
            self.require_active()?;
            self.provider.complete_measured(request, context).await
        })
    }
}
