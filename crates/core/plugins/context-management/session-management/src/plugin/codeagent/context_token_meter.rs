//! `context-token-meter` 的 Cordis 适配入口：把 ContextTokenMeter 绑定进 `ContextTokenMeterService` 并发布到运行代次。
//!
//! 服务类型由共享契约层 `core-services` 定义，本 crate 只负责生命周期：
//! `prepare` 生成运行输入 → `inject` 声明服务依赖 → `apply` 提供服务实例；
//! 调用方只依赖 `core-services` 即可按 `ContextTokenMeterService::NAME` 解析，不需要依赖本插件。

use std::convert::Infallible;
use std::sync::Arc;

use context_management_contracts::context::service::ContextTokenMeterService;
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, ResourceError, Service};

use crate::codeagent::context_token_meter::ContextTokenMeter;

impl Plugin for ContextTokenMeter {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        ContextTokenMeterService::NAME
    }

    fn prepare(&self, (): Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(())
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        // 计量口径单源在插件内部完成（锚点回溯 + 本地粗估 + 附件预估注册表），
        // 不反向依赖 context / session：消息由调用方经入参传入，因此无服务依赖。
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        _input: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        context.provide(Arc::new(self.window_cache()))?;
        context.provide(Arc::new(ContextTokenMeterService {
            api: Box::new(self.clone()),
        }))?;
        Ok(())
    }
}
