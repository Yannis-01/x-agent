//! 单独运行的纯文本 Agent 插件。调用方提供模型，默认工具端口拒绝派发。

use crate::codeagent_plugin_agent_runtime::agent_loop::{
    EmptyToolGateway, Kernel, KernelModelProvider, KernelUnavailable,
};
use cordis_plugin_sdk::{
    GenerationCancellation, InjectSpec, Plugin, PluginRunContext, ResourceError, Service,
};
use std::{convert::Infallible, sync::Arc};

pub struct TextKernelService {
    generation: GenerationCancellation,
}

impl Service for TextKernelService {
    const NAME: &'static str = "codeagent.kernel.text";
}

impl TextKernelService {
    pub fn kernel<'a, P: KernelModelProvider>(
        &self,
        provider: &'a P,
    ) -> Result<Kernel<'a, P, EmptyToolGateway>, KernelUnavailable> {
        if self.generation.is_cancelled() {
            return Err(KernelUnavailable);
        }
        Ok(Kernel::text_only(provider))
    }
}

pub struct TextKernelPlugin;

impl Plugin for TextKernelPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        TextKernelService::NAME
    }

    fn prepare(&self, (): ()) -> Result<(), Infallible> {
        Ok(())
    }

    fn inject(&self, (): &()) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, context: PluginRunContext, (): &()) -> Result<(), ResourceError> {
        context.provide(Arc::new(TextKernelService {
            generation: context.cancellation(),
        }))?;
        Ok(())
    }
}
