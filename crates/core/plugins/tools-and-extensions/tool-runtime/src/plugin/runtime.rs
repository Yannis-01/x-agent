//! One typed Runtime service per Cordis generation, with actual owned work.
use crate::{
    ToolRuntimeHost,
    runtime::{checked::CheckedToolRuntime, engine::RuntimeEngine},
};
use agent_runtime_contracts::services::execution_and_scheduling::events::{
    AgentLoopStart, AgentLoopStartEvent, EventEnvelope,
};
use cordis_plugin_sdk::{
    InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext, ResourceError, Service,
};
use std::{convert::Infallible, sync::Arc};
use tool_execution_contracts::{ToolRuntimeError, ToolRuntimeService};

pub struct ToolRuntimeProviderPlugin;
#[derive(Debug, thiserror::Error)]
pub enum ToolRuntimeProviderError {
    #[error(transparent)]
    Resource(#[from] ResourceError),
    #[error(transparent)]
    Runtime(#[from] ToolRuntimeError),
}
impl Plugin for ToolRuntimeProviderPlugin {
    type Config = Arc<ToolRuntimeHost>;
    type Input = Arc<ToolRuntimeHost>;
    type PrepareError = Infallible;
    type ApplyError = ToolRuntimeProviderError;
    fn name(&self) -> &str {
        ToolRuntimeService::NAME
    }
    fn prepare(&self, host: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(host)
    }
    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }
    async fn apply(
        &self,
        context: PluginRunContext,
        host: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let engine = RuntimeEngine::new(
            host.inner.clone(),
            context.cancellation(),
            context.context().clone(),
        );
        let retiring = engine.clone();
        context
            .defer("tool-runtime-owned-calls", move || async move {
                retiring.retire().await
            })
            .map_err(ResourceError::from)?;
        context.provide(Arc::new(
            crate::plugin::discovery::ToolSessionDiscoveryService::new(engine.clone()),
        ))?;
        let policies = Arc::clone(&host.inner.agent_policies);
        mount_loop_start(context.clone(), Arc::clone(host), policies.clone())?;
        context.provide(Arc::new(ToolRuntimeService::new(Arc::new(
            CheckedToolRuntime::new(
                host.inner.authority.clone(),
                engine,
                host.inner.diagnostics.recorder.clone(),
                policies,
            ),
        ))))?;
        Ok(())
    }
}

/// Subscribe to `agent.loop_start` so loop-originated calls can defer their
/// access policy to the Runtime instead of translating the snapshot themselves.
fn mount_loop_start(
    context: PluginRunContext,
    host: Arc<ToolRuntimeHost>,
    policies: Arc<crate::runtime::agent_policy::AgentPolicyRegistry>,
) -> Result<(), ResourceError> {
    context.on(Listener::<AgentLoopStartEvent>::new(
        move |_, envelope: EventEnvelope<AgentLoopStart>| {
            let policies = policies.clone();
            let host = host.clone();
            Box::pin(async move {
                let payload = envelope.properties;
                let identity =
                    agent_runtime_contracts::execution_and_scheduling::runtime::AgentIdentity {
                        runtime_id: payload.agent_context.identity.runtime_id.clone(),
                        session_id: payload.session_id.clone(),
                        agent_instance_id: payload.agent_context.identity.agent_instance_id.clone(),
                    };
                let _ = policies.register(
                    &identity,
                    &payload.agent_context,
                    &host.inner.authority_minter,
                );
                Ok(())
            })
        },
    )
    .options(ListenerOptions::global()))?;
    Ok(())
}
