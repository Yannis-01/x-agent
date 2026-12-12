//! 为宿主注入的模型端口绑定 Cordis 代次，保留 Provider 的身份和用量行为。

use cordis_plugin_sdk::GenerationCancellation;
use core_contracts::{
    CallContext, ErrorCategory, KernelModelProvider, KernelModelRequest, ModelChunk,
    ModelChunkStream, TextProviderIdentity,
};
use futures_util::{StreamExt, stream};
use model_access_contracts::services::{ModelBackend, ModelFuture, ModelProviderService};
use std::sync::Arc;

pub fn managed_model_provider<P: KernelModelProvider + 'static>(
    provider: Arc<P>,
    generation: GenerationCancellation,
) -> ModelProviderService {
    ModelProviderService::new(ManagedModelProvider {
        provider,
        generation,
    })
}

struct ManagedModelProvider<P> {
    provider: Arc<P>,
    generation: GenerationCancellation,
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

    fn stream<'a>(
        &'a self,
        request: KernelModelRequest<'a>,
        context: CallContext,
    ) -> ModelChunkStream<'a> {
        Box::pin(
            stream::once(async move {
                let result = self.complete(request, context).await;
                let mut chunks = Vec::with_capacity(2);
                // A non-streaming provider still supplies a complete block for persistence and views.
                if let Ok(reply) = &result {
                    chunks.push(crate::completed_block(reply));
                }
                chunks.push(ModelChunk::Finish(result));
                chunks
            })
            .flat_map(stream::iter),
        )
    }

    fn complete<'a>(
        &'a self,
        request: KernelModelRequest<'a>,
        context: CallContext,
    ) -> ModelFuture<'a> {
        Box::pin(async move {
            self.require_active()?;
            self.provider.complete(request, context).await
        })
    }
}
