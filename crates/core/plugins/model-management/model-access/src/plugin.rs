//! 将显式注入的模型端口注册为运行时代次拥有的服务。

use cordis_plugin_sdk::{
    GenerationCancellation, InjectSpec, Plugin, PluginRunContext, ResourceError, Service,
};
use core_contracts::{CallContext, ErrorCategory};
use core_contracts::{
    KernelModelProvider, KernelModelRequest, ModelFailure, ModelReply, TextProviderIdentity,
};
pub use core_services::base::ModelProviderService;
use core_services::base::{ModelBackend, ModelFuture};
use std::{convert::Infallible, marker::PhantomData, sync::Arc};

/// 供应用显式绑定实现，本机回环模型也可使用其专用插件入口。
pub struct ModelProviderPlugin<P>(PhantomData<fn() -> P>);

impl<P> ModelProviderPlugin<P> {
    pub const fn new() -> Self {
        Self(PhantomData)
    }
}

impl<P> Default for ModelProviderPlugin<P> {
    fn default() -> Self {
        Self::new()
    }
}

impl<P: KernelModelProvider + 'static> Plugin for ModelProviderPlugin<P> {
    type Config = P;
    type Input = Arc<P>;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        ModelProviderService::NAME
    }

    fn prepare(&self, provider: P) -> Result<Self::Input, Self::PrepareError> {
        Ok(Arc::new(provider))
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        provider: &Arc<P>,
    ) -> Result<(), ResourceError> {
        context.provide(Arc::new(ModelProviderService::new(ManagedModelProvider {
            provider: provider.clone(),
            generation: context.cancellation(),
        })))?;
        Ok(())
    }
}

/// 已初始化的模型端口。复用原有身份和核算，退役后停止接纳新调用。
struct ManagedModelProvider<P> {
    provider: Arc<P>,
    generation: GenerationCancellation,
}

impl<P> Clone for ManagedModelProvider<P> {
    fn clone(&self) -> Self {
        Self {
            provider: self.provider.clone(),
            generation: self.generation.clone(),
        }
    }
}

impl<P> ManagedModelProvider<P> {
    pub fn is_active(&self) -> bool {
        !self.generation.is_cancelled()
    }

    fn require_active(&self) -> Result<(), ErrorCategory> {
        if !self.is_active() {
            return Err(ErrorCategory::Unavailable);
        }
        Ok(())
    }
}

impl<P: KernelModelProvider> KernelModelProvider for ManagedModelProvider<P> {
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

    async fn complete(
        &self,
        request: KernelModelRequest<'_>,
        context: CallContext,
    ) -> Result<ModelReply, ErrorCategory> {
        self.require_active()?;
        self.provider.complete(request, context).await
    }

    async fn complete_measured(
        &self,
        request: KernelModelRequest<'_>,
        context: CallContext,
    ) -> Result<ModelReply, ModelFailure> {
        self.require_active()?;
        // 已开始的调用沿用原取消规则，并将原始用量回执交回应用核算。
        self.provider.complete_measured(request, context).await
    }
}

impl<P: KernelModelProvider + 'static> ModelBackend for ManagedModelProvider<P> {
    fn is_active(&self) -> bool {
        ManagedModelProvider::is_active(self)
    }
    fn preflight(
        &self,
        request: &KernelModelRequest<'_>,
        context: &CallContext,
    ) -> Result<(), ErrorCategory> {
        KernelModelProvider::preflight(self, request, context)
    }
    fn text_provider_identity(&self) -> Option<TextProviderIdentity> {
        KernelModelProvider::text_provider_identity(self)
    }
    fn approval_provider_identity(&self) -> Option<TextProviderIdentity> {
        KernelModelProvider::approval_provider_identity(self)
    }
    fn pins_dispatch_configuration(&self) -> bool {
        KernelModelProvider::pins_dispatch_configuration(self)
    }
    fn complete<'a>(
        &'a self,
        request: KernelModelRequest<'a>,
        context: CallContext,
    ) -> ModelFuture<'a, ErrorCategory> {
        Box::pin(KernelModelProvider::complete(self, request, context))
    }
    fn complete_measured<'a>(
        &'a self,
        request: KernelModelRequest<'a>,
        context: CallContext,
    ) -> ModelFuture<'a, ModelFailure> {
        Box::pin(KernelModelProvider::complete_measured(
            self, request, context,
        ))
    }
}

mod factory;
pub use factory::{Activation, Factory};
