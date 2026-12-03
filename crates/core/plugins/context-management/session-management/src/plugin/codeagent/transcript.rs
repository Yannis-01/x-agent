//! `transcript` 的 Cordis 适配入口：把 Transcript 绑定进 `TranscriptService` 并发布到运行代次。
//!
//! 服务类型由共享契约层 `core-services` 定义，本 crate 只负责生命周期：
//! `prepare` 生成运行输入 → `inject` 声明服务依赖 → `apply` 提供服务实例；
//! 装配时启用一个后端（transcript-jsonl 或 transcript-sqlite），由该后端在 apply 阶段调用 `register_store`。

use std::convert::Infallible;
use std::sync::Arc;

use context_management_contracts::session_management::service::session::transcript::TranscriptService;
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, ResourceError, Service};

use crate::codeagent::transcript::Transcript;

impl Plugin for Transcript {
    type Config = ();
    type Input = Arc<Transcript>;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        TranscriptService::NAME
    }

    fn prepare(&self, (): Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(Arc::new(Transcript::new()))
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        // 契约层不依赖其它业务服务；后端由装配方在 apply 时注册。
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        input: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        context.provide(Arc::new(TranscriptService {
            api: Box::new((**input).clone()),
        }))?;
        Ok(())
    }
}
