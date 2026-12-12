//! `compact-llm` 的 Cordis 适配入口：把引擎注册进 compact 的 `CompactEngine` 插槽，
//! 并发布 `CompactLlmService`。
//!
//! 注册在 apply 阶段一次性完成；运行期 compact 只经插槽调度引擎，不反向依赖本插件。
//! 模型运行时按需解析：模型服务尚未挂载时引擎返回 `CompactError::Engine`，不影响启动。

use std::{convert::Infallible, sync::Arc};

use context_management_contracts::session_management::compact::CompactError;
use context_management_contracts::session_management::service::compact::{
    CompactLlmService, CompactService,
};
use cordis_plugin_sdk::{
    InjectSpec, Plugin, PluginRunContext, ResourceError, Service, ServiceLookupError,
};
use model_access_contracts::LlmRuntimeService;

use crate::codeagent::compact_llm::CompactLlm;

/// 挂载失败原因：compact 服务不可用或引擎注册被拒。
#[derive(Debug, thiserror::Error)]
pub enum CompactLlmPluginError {
    #[error("compact dependency unavailable")]
    Lookup(#[from] ServiceLookupError),
    #[error("cannot publish compact-llm service")]
    Registration(#[from] ResourceError),
    #[error("compact engine registration rejected: {0:?}")]
    Engine(CompactError),
}

/// 挂载 compact-llm 引擎的 Cordis 插件。
pub struct CompactLlmPlugin;

impl Plugin for CompactLlmPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = CompactLlmPluginError;

    fn name(&self) -> &str {
        CompactLlmService::NAME
    }

    fn prepare(&self, (): Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(())
    }

    fn inject(&self, (): &Self::Input) -> InjectSpec {
        // 引擎注册进 compact 插槽，因此必须先等 compact 发布。
        InjectSpec::none()
            .require::<CompactService>()
            .optional::<LlmRuntimeService>()
            .optional::<core_runtime_services::llm::SessionModelRoutes>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        (): &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let compact = context.get::<CompactService>()?;
        // 先发布服务：provide 失败时不会留下无法撤销的引擎注册。
        context.provide(Arc::new(CompactLlmService))?;
        // TODO(design): compact 的引擎槽是 OnceLock，暂不支持同代替换；热更新二次 apply
        // 会得到 EngineAlreadyRegistered，待 compact 提供代次化注册接口后消除。
        let engine = CompactLlm::new(context.clone());
        compact
            .call(|service, _| service.api.register_engine(Box::new(engine)))
            .map_err(|error| {
                CompactLlmPluginError::Engine(CompactError::Engine(error.to_string()))
            })?
            .map_err(CompactLlmPluginError::Engine)?;
        Ok(())
    }
}
