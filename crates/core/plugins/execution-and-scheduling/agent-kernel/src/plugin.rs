//! `agent_kernel` 的 Cordis 适配入口（p5：唯一 Loop 执行服务）。
//!
//! 经 inject 声明四必需端口（ModelPort/ToolPort/RunStore/PolicyService）与可选
//! ContextAssembler；四端口未就绪不激活。激活后发布 `agent_kernel.loop_factory.v1`
//! 与 `agent_kernel.runtime.v1`。EventSink 与任务派发随本代次创建：派发使用代次
//! 所有的 `spawn_task`，退役时随代次取消在途驱动。

mod event_sink;
mod factory;
pub mod host_context;
pub(crate) mod kernel_adapters;
pub mod loop_hooks;
mod ports;
mod run_store;
mod runtime_provider;

use std::sync::Arc;

use agent_runtime_contracts::agent_kernel::{
    AgentKernelContextAssemblerService, AgentKernelLoopFactoryService, AgentKernelModelPortService,
    AgentKernelPolicyService, AgentKernelRunStoreService, AgentKernelRuntimeService,
    AgentKernelToolPortService, ContextAssembler,
};
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext};
use core_contracts::agent_kernel::{KernelError, KernelErrorCode};
use futures_util::future::BoxFuture;

use crate::AgentKernelEventSinkService;
use crate::r#loop::{AgentKernel, KernelHandle, KernelPorts, LoopSpawner};
use host_context::{AgentKernelHostContextService, HostContextRegistry};
use loop_hooks::CordisLoopHooks;
use ports::{
    ContextAssemblerRef, EventSinkRef, ModelPortRef, PolicyServiceRef, RunStoreRef, ToolPortRef,
};

pub use event_sink::{AgentKernelEventSinkConfig, AgentKernelEventSinkPlugin};
pub use factory::{Activation, AgentKernelPlugin};
pub use kernel_adapters::CommittedFactProjection;
pub use run_store::SqliteRunStorePlugin;
pub use runtime_provider::{AgentRuntimeProviderPlugin, ContextBinder};

/// 代次所有的任务派发：退役时由框架取消在途 LoopDriver。
struct CordisSpawner {
    ctx: PluginRunContext,
}

impl LoopSpawner for CordisSpawner {
    fn spawn(&self, future: BoxFuture<'static, ()>) -> Result<(), KernelError> {
        self.ctx
            .spawn_task(future)
            .map(|_| ())
            .map_err(|_| KernelError::new(KernelErrorCode::NotReady, "kernel generation is closed"))
    }
}

impl Plugin for AgentKernelPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = std::convert::Infallible;
    type ApplyError = std::io::Error;

    fn name(&self) -> &str {
        crate::PLUGIN_ID
    }

    fn prepare(&self, _config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(())
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .require::<AgentKernelModelPortService>()
            .require::<AgentKernelToolPortService>()
            .require::<AgentKernelRunStoreService>()
            .require::<AgentKernelPolicyService>()
            .require::<AgentKernelEventSinkService>()
            .optional::<AgentKernelContextAssemblerService>()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        _input: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let model = ctx
            .get::<AgentKernelModelPortService>()
            .map_err(std::io::Error::other)?;
        let tools = ctx
            .get::<AgentKernelToolPortService>()
            .map_err(std::io::Error::other)?;
        let store = ctx
            .get::<AgentKernelRunStoreService>()
            .map_err(std::io::Error::other)?;
        let policy = ctx
            .get::<AgentKernelPolicyService>()
            .map_err(std::io::Error::other)?;
        let events = ctx
            .get::<AgentKernelEventSinkService>()
            .map_err(std::io::Error::other)?;
        let assembler = self.assembler.clone().or_else(|| {
            ctx.get::<AgentKernelContextAssemblerService>()
                .ok()
                .map(|service| Arc::new(ContextAssemblerRef(service)) as Arc<dyn ContextAssembler>)
        });
        let host_contexts = self
            .host_contexts
            .clone()
            .unwrap_or_else(|| Arc::new(HostContextRegistry::default()));
        ctx.provide(Arc::new(AgentKernelHostContextService {
            contexts: Arc::clone(&host_contexts),
        }))
        .map_err(std::io::Error::other)?;
        let ports = KernelPorts {
            model: Arc::new(ModelPortRef(model)),
            tools: Arc::new(ToolPortRef(tools)),
            store: Arc::new(RunStoreRef(store)),
            policy: Arc::new(PolicyServiceRef(policy)),
            assembler,
            events: Some(Arc::new(EventSinkRef(events))),
            hooks: Some(Arc::new(CordisLoopHooks::new(ctx.clone()))),
            host_context: None,
            host_contexts: Some(host_contexts),
            spawner: Some(Arc::new(CordisSpawner { ctx: ctx.clone() })),
        };
        let kernel = AgentKernel::new(ports.with_projection(self.projection.clone()));
        if let Some(projection) = &self.projection {
            ctx.spawn_task(projection.clone().recover())
                .map_err(std::io::Error::other)?;
        }
        ctx.provide(Arc::new(AgentKernelLoopFactoryService {
            api: Box::new(KernelHandle(kernel.clone())),
        }))
        .map_err(std::io::Error::other)?;
        ctx.provide(Arc::new(AgentKernelRuntimeService {
            api: Box::new(KernelHandle(kernel.clone())),
        }))
        .map_err(std::io::Error::other)?;
        Ok(())
    }
}
