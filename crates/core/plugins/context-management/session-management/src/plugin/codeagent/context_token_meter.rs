//! `context-token-meter` 的 Cordis 适配入口：把 ContextTokenMeter 绑定进 `ContextTokenMeterService` 并发布到运行代次。
//!
//! 服务类型由共享契约层 `core-services` 定义，本 crate 只负责生命周期：
//! `prepare` 生成运行输入 → `inject` 声明服务依赖 → `apply` 提供服务实例；
//! 调用方只依赖 `core-services` 即可按 `ContextTokenMeterService::NAME` 解析，不需要依赖本插件。

use std::convert::Infallible;
use std::sync::Arc;

use context_management_contracts::context::service::ContextTokenMeterService;
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, ResourceError, Service};

use crate::codeagent::context_token_meter::{ContextTokenBreakdownService, ContextTokenMeter};

impl Service for ContextTokenBreakdownService {
    const NAME: &'static str = "codeagent.context.token.breakdown";
}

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
        (): &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        // 存根访问视图（`access == None`）而不是 apply 代次上下文：后者在 fiber 重启后
        // 解析会返回 `InactiveContext`，前者可跨代次长期复用。
        let root = context.context().root();
        let meter = self.clone().with_root(root);
        // 汇总口径走契约服务，按类型明细走本地服务：两者同一套估算。
        context.provide(Arc::new(ContextTokenBreakdownService::new(meter.clone())))?;
        context.provide(Arc::new(ContextTokenMeterService {
            api: Box::new(meter),
        }))?;
        Ok(())
    }
}
