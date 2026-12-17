//! 把 Tool Runtime 的注册表投影为上下文域消费的工具目录。
//!
//! 上下文模块按 `ToolCatalogService` 槽读取工具清单；本插件是它的工具域实现，
//! 用宿主签发的权限域铸造调用方，返回运行时当前可见的全部工具。实例级的
//! allow/deny 由 `agent` 参数定位：给出代理实例时，这里从 `agent.loop_start`
//! 登记的策略表取出该实例的策略并过滤清单。

use crate::{ToolSessionDiscoveryService, runtime::agent_policy::AgentPolicyRegistry};
use agent_runtime_contracts::execution_and_scheduling::runtime::AgentIdentity;
use context_management_contracts::{
    BoxFuture, ToolCatalogApi, ToolCatalogError, ToolCatalogService, ToolSchema,
};
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, ResourceError, Service};
use core_contracts::{AgentId, ModelRef, SessionId};
use std::{convert::Infallible, sync::Arc};
use tool_execution_contracts::{DeferralContext, ToolDeferralPolicy};
use tool_execution_contracts::{
    ToolAccessPolicy, ToolAuthority, ToolCatalog, ToolRuntimeService, ToolSchemaQuery,
};

/// 发布工具目录所需的宿主依赖。
pub struct ToolCatalogProviderInput {
    pub runtime: Arc<ToolRuntimeService>,
    pub authority: Arc<ToolAuthority>,
    /// Decides whether one request defers its deferrable tools.
    pub policy: Arc<dyn ToolDeferralPolicy>,
    /// Per-instance policies registered from agent.loop_start.
    pub policies: Arc<AgentPolicyRegistry>,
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
        InjectSpec::none().optional::<crate::ToolSessionDiscoveryService>()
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
                run: context.clone(),
                policy: Arc::clone(&input.policy),
                policies: Arc::clone(&input.policies),
            }),
        }))?;
        Ok(())
    }
}

struct RuntimeCatalog {
    runtime: Arc<ToolRuntimeService>,
    authority: Arc<ToolAuthority>,
    run: PluginRunContext,
    policy: Arc<dyn ToolDeferralPolicy>,
    policies: Arc<AgentPolicyRegistry>,
}

impl RuntimeCatalog {
    /// 宿主级调用方：身份只用于通过运行时的权限域校验，不代表某个 agent 实例。
    fn policies(&self) -> &AgentPolicyRegistry {
        &self.policies
    }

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
    fn list_tools<'a>(
        &'a self,
        session_id: &'a SessionId,
        agent: Option<&'a AgentIdentity>,
        model: &'a ModelRef,
    ) -> BoxFuture<'a, Result<Vec<ToolSchema>, ToolCatalogError>> {
        // 契约要求异步返回（工具定义变换要在派发定义事件后读取清单）；本实现仍是同步取数，
        // 变换事件接入时在这里改为真正等待，调用方的异步边界已经就位。
        Box::pin(async move {
            // Current consumers apply instance policies using the options bound to their run.
            // An explicitly scoped lookup must never return the unfiltered session list.
            if agent.is_some() {
                return Err(ToolCatalogError::Unavailable(
                    "agent-scoped tool catalog is unavailable".into(),
                ));
            }
            let caller = self.caller(session_id)?;
            let access = match agent {
                Some(identity) => self.policies().resolve_identity(identity).ok_or_else(|| {
                    ToolCatalogError::Unavailable("agent tool policy is not registered".into())
                })?,
                None => ToolAccessPolicy::new(
                    caller,
                    self.authority.root_scope(),
                    None,
                    Default::default(),
                )
                .map_err(|error| ToolCatalogError::Unavailable(error.to_string()))?,
            };
            let discovery = self
                .run
                .get::<ToolSessionDiscoveryService>()
                .and_then(|service| service.call(|service, _| service.clone()))
                .map_err(|_| {
                    ToolCatalogError::Unavailable("tool session discovery is unavailable".into())
                })?;
            let deferrable_chars = discovery
                .deferrable_chars(&access)
                .map_err(|error| ToolCatalogError::Unavailable(error.to_string()))?;
            let defer_loading = self.policy.should_defer(DeferralContext {
                session_id,
                model,
                deferrable_chars,
            });
            let mut query = ToolSchemaQuery::new(access);
            query.defer_loading = defer_loading;
            let snapshot = self
                .runtime
                .schemas(&query)
                .map_err(|error| ToolCatalogError::Unavailable(error.to_string()))?;
            Ok(snapshot
                .into_infos()
                .into_iter()
                .map(|info| ToolSchema {
                    name: info.schema.name.to_string(),
                    description: Some(info.schema.description),
                    input_schema: info.schema.input_schema,
                    cache_control: None,
                    allowed_callers: None,
                    defer_loading: None,
                    eager_input_streaming: None,
                    strict: None,
                })
                .collect())
        })
    }
}
