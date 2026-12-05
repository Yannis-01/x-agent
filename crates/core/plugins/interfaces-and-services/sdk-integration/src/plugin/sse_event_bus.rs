//! SSE 事件总线的 Cordis 组件：装配 EventBus、注册领域事件映射并发布类型化 Service。
//!
//! 业务模块：`bus`（通知与分发）、`encode`（SSE 帧编码）、`epoch`（运行身份）、
//! `mapping`（领域事件映射）、`routing`（目录路由）、`sse_stream`（流适配器）、
//! `transform`（事件转换）。映射表由组合根静态声明注入，业务插件零 SSE 知识；
//! `SseEventBusService` 是平台内部槽，仅组合根接线使用。

mod bus;
mod encode;
mod epoch;
mod mapping;
mod routing;
mod service;
mod sse_stream;
mod transform;

pub use bus::{
    BROADCAST_CAPACITY, EventBus, EventBusOptions, EventListener, STREAMING_CHANNEL_CAPACITY,
};
pub use mapping::{
    ErasedMapping, EventMapping, Notification, NotificationScope, WaterfallEventMapping,
};
pub use routing::{EventRouting, GLOBAL_EVENT_TYPES};
pub use sse_stream::{
    DEFAULT_HEARTBEAT_INTERVAL_MS, SseStreamOptions, Termination, create_global_sse_stream,
    create_instance_sse_stream,
};

use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Service};
use core_contracts::sse_event::SseEventSource;
pub use service::SseEventBusService;
use std::{convert::Infallible, sync::Arc};

/// 组件装配参数：领域事件映射表与快照端口。
#[derive(Clone, Default)]
pub struct SseEventBusConfig {
    /// 领域事件映射表（组合根静态声明）。
    pub mappings: Vec<ErasedMapping>,
    /// 总线上下文规则。
    pub options: EventBusOptions,
    /// 权威快照与订阅范围端口；组件测试可以省略。
    pub source: Option<Arc<dyn SseEventSource>>,
}

/// SSE 事件总线组件：挂载后发布 `SseEventBusService`，并按映射表注册领域事件监听。
pub struct SseEventBusPlugin;

impl Plugin for SseEventBusPlugin {
    type Config = SseEventBusConfig;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = std::io::Error;

    fn name(&self) -> &str {
        SseEventBusService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let mut options = config.options.clone();
        options.require_source_context = config.source.is_some();
        let generation = context.cancellation();
        let bus = tokio::task::spawn_blocking(move || {
            EventBus::new_with_generation(options, Some(generation))
        })
        .await
        .map_err(std::io::Error::other)??;
        let retired = bus.clone();
        context
            .defer("effect", move || async move {
                retired.retire().await;
                Ok::<(), Infallible>(())
            })
            .map_err(std::io::Error::other)?;
        let mut service = SseEventBusService::new(bus);
        if let Some(source) = config.source.clone() {
            service = service.with_source(source);
        }
        for mapping in &config.mappings {
            mapping
                .register(&context, &service)
                .map_err(std::io::Error::other)?;
        }
        context
            .provide(Arc::new(service))
            .map_err(std::io::Error::other)?;
        Ok(())
    }
}
