//! 把 Tool Runtime 的注册表投影为上下文域消费的工具目录。
//!
//! 上下文模块按 `ToolCatalogService` 槽读取工具清单；本插件是它的工具域实现，
//! 用宿主签发的权限域铸造调用方，返回运行时当前可见的全部工具。实例级
//! 的 allow/deny 不在这里应用，由持有策略的 agent-runtime 在拿到清单后过滤。

use context_management_contracts::pending_deps::{
    ToolCatalogApi, ToolCatalogError, ToolCatalogService, ToolDefinition, ToolsContext,
};
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, ResourceError, Service};
use core_contracts::{AgentId, ModelRef, SessionId};
use std::{convert::Infallible, sync::Arc};
use tool_execution_contracts::{
    ToolAccessPolicy, ToolAuthority, ToolCatalog, ToolRuntimeService, ToolSchemaQuery,
};

/// 发布工具目录所需的宿主依赖。
pub struct ToolCatalogProviderInput {
    pub runtime: Arc<ToolRuntimeService>,
    pub authority: Arc<ToolAuthority>,
}

/// 以 Tool Runtime 为来源发布 `ToolCatalogService`。
pub struct ToolCatalogProviderPlugin;

impl Plugin for ToolCatalogProviderPlugin {
    type Config = ToolCatalogProviderInput;
    type Input = Arc<ToolCatalogProviderInput>;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        ToolCatalogService::NAME
    }

    fn prepare(&self, input: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(Arc::new(input))
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        input: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        context.provide(Arc::new(ToolCatalogService {
            api: Box::new(RuntimeCatalog {
                runtime: Arc::clone(&input.runtime),
                authority: Arc::clone(&input.authority),
            }),
        }))?;
        Ok(())
    }
}

struct RuntimeCatalog {
    runtime: Arc<ToolRuntimeService>,
    authority: Arc<ToolAuthority>,
}

impl RuntimeCatalog {
    /// 宿主级调用方：身份只用于通过运行时的权限域校验，不代表某个 agent 实例。
    fn caller(
        &self,
        session_id: &SessionId,
    ) -> Result<tool_execution_contracts::TrustedCaller, ToolCatalogError> {
        self.authority
            .caller(
                AgentId::new(session_id.as_str().to_owned()),
                session_id.clone(),
                Vec::new(),
            )
            .map_err(|_| ToolCatalogError::Unavailable("tool caller identity is invalid".into()))
    }
}

impl ToolCatalogApi for RuntimeCatalog {
    /// 契约把请求模型作为清单的上下文传入；本实现暂不按模型收窄清单，保持原有可见集合。
    fn list_tools(
        &self,
        session_id: &SessionId,
        _model: &ModelRef,
    ) -> Result<ToolsContext, ToolCatalogError> {
        let caller = self.caller(session_id)?;
        let policy = ToolAccessPolicy::new(
            caller,
            self.authority.root_scope(),
            None,
            Default::default(),
        )
        .map_err(|error| ToolCatalogError::Unavailable(error.to_string()))?;
        let snapshot = self
            .runtime
            .schemas(&ToolSchemaQuery::new(policy))
            .map_err(|error| ToolCatalogError::Unavailable(error.to_string()))?;
        Ok(ToolsContext {
            definitions: snapshot
                .into_infos()
                .into_iter()
                .map(|info| {
                    ToolDefinition::new(
                        info.schema.name.to_string(),
                        info.schema.description,
                        info.schema.input_schema,
                    )
                })
                .collect(),
        })
    }
}
