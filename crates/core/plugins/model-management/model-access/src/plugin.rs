//! 将显式注入的单模型端口发布为由 Cordis 代次管理的服务。

use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, ResourceError, Service};
use core_contracts::KernelModelProvider;
pub use model_access_contracts::services::ModelProviderService;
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
        context.provide(Arc::new(
            agent_model_inference_support::managed_model_provider(
                provider.clone(),
                context.cancellation(),
            ),
        ))?;
        Ok(())
    }
}

mod factory;
pub use factory::{Activation, Factory};
