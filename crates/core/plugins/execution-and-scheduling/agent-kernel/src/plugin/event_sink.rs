//! `agent_kernel.event_sink.v1` 的 Cordis 适配：以宿主注入的 PublicationBus
//! 构造生产 SseEventSink 并发布服务槽（PR-5）。PublicationBus 由宿主以现有
//! 宿主总线的作用域绑定与发布键去重实现；本插件不持有业务状态。

use std::sync::Arc;

use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Service};

use crate::r#loop::LoopHostContexts;
use crate::publish::{AgentKernelEventSinkService, FactProjector, PublicationBus, SseEventSink};

/// 发布生产 EventSink 所需的宿主接缝与已绑定 workspace。
#[derive(Clone)]
pub struct AgentKernelEventSinkConfig {
    /// 宿主发布接缝（走作用域绑定的 cordis 事件路径，发布键去重归总线）。
    pub bus: Arc<dyn PublicationBus>,
    /// 已绑定的工作区作用域；None 表示待宿主按 Turn 绑定。
    pub workspace: Option<String>,
    /// 按 Turn／Run 解析会话工作区的宿主登记簿；None 时回退 workspace。
    pub contexts: Option<Arc<dyn LoopHostContexts>>,
    /// 按调用编号取「请求执行的工具名称」；None 时审批请求不带工具名称。
    pub tool_names: Option<Arc<dyn Fn(&str, &str) -> Option<String> + Send + Sync>>,
    /// 判定会话是否静默（不落盘）；None 时所有会话都按普通会话发布。
    pub silent_sessions: Option<Arc<dyn Fn(&str) -> bool + Send + Sync>>,
}

/// 挂载后发布 `agent_kernel.event_sink.v1`。
pub struct AgentKernelEventSinkPlugin;

impl Plugin for AgentKernelEventSinkPlugin {
    type Config = AgentKernelEventSinkConfig;
    type Input = AgentKernelEventSinkConfig;
    type PrepareError = std::convert::Infallible;
    type ApplyError = std::io::Error;

    fn name(&self) -> &str {
        AgentKernelEventSinkService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        input: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let sink = SseEventSink::new(
            Arc::clone(&input.bus),
            Arc::new(FactProjector::new()),
            input.workspace.clone(),
        )
        .with_contexts(input.contexts.clone())
        .with_tool_names(input.tool_names.clone())
        .with_silent_sessions(input.silent_sessions.clone());
        ctx.provide(Arc::new(AgentKernelEventSinkService {
            api: Box::new(sink),
        }))
        .map_err(std::io::Error::other)?;
        Ok(())
    }
}
