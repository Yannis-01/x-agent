//! SSE 事件总线的 Cordis 组件：装配 EventBus 并发布类型化 Service。
//!
//! 业务模块：`backlog`（per-session 积压区）、`bus`（汇聚与分发）、
//! `encode`（SSE 帧编码）、`epoch`（服务纪元）、`persistence`（内存降级）、
//! `routing`（目录路由）、`sse_stream`（流适配器）、`transform`（事件转换）。
//! 短期持久化回放窗口（SQLite `event_backlog` 表）由组合根经
//! `core_contracts::EventService` 端口注入，总线不耦合具体存储。

mod backlog;
mod bus;
mod encode;
mod epoch;
mod persistence;
mod routing;
mod sse_stream;
mod transform;

pub use bus::{
    BROADCAST_CAPACITY, DEFAULT_MAX_BACKLOG, DEFAULT_PER_SESSION_MAX_BACKLOG, EventBus,
    EventBusOptions, EventListener, STREAMING_CHANNEL_CAPACITY,
};
pub use persistence::InMemoryEventService;
pub use routing::{EventRouting, GLOBAL_EVENT_TYPES};
pub use sse_stream::{
    DEFAULT_HEARTBEAT_INTERVAL_MS, SseStreamOptions, Termination, create_global_sse_stream,
    create_instance_sse_stream,
};

use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Service};
use core_contracts::sse_event::{
    EventPersistence, EventService, ReplayGate, ServerEvent, SseEventSource,
};
use sdk_integration_contracts::services::sse_event::SseEventBusService;
use std::{convert::Infallible, sync::Arc};

/// 组件装配参数：持久化实现与总线容量。
#[derive(Clone)]
pub struct SseEventBusConfig {
    /// 事件回放端口实现：SQLite 短期窗口或进程内缓存。
    pub event_service: Arc<dyn EventService>,
    /// 总线容量。
    pub options: EventBusOptions,
    /// 业务事务 outbox 与权威快照；组件测试可以省略。
    pub source: Option<Arc<dyn SseEventSource>>,
}

/// SSE 事件总线组件：挂载后发布 `SseEventBusService` 供传输层与业务模块消费。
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
        let event_service = config.event_service.clone();
        let mut options = config.options.clone();
        options.require_source_context = config.source.is_some();
        let generation = context.cancellation();
        let bus = tokio::task::spawn_blocking(move || {
            EventBus::new_with_generation(event_service, options, Some(generation))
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
            service = service.with_source(source.clone());
            let registration =
                service.register_scoped_replay_gate(Arc::new(SourceGate(source.clone())));
            context
                .defer("effect", move || async move {
                    drop(registration);
                    Ok::<(), Infallible>(())
                })
                .map_err(std::io::Error::other)?;
            let publisher = service.clone();
            let cancellation = context.cancellation();
            let worker = tokio::spawn(async move {
                let mut maintenance = tokio::time::Instant::now();
                while !cancellation.is_cancelled() {
                    if maintenance.elapsed() >= std::time::Duration::from_secs(60) {
                        let _ = publisher.maintain_async().await;
                        maintenance = tokio::time::Instant::now();
                    }
                    let read = source.clone();
                    let pending = tokio::task::spawn_blocking(move || read.pending(128)).await;
                    match pending {
                        Ok(Ok(events)) => {
                            for input in events {
                                if cancellation.is_cancelled() {
                                    break;
                                }
                                match publisher.append_async(input).await {
                                    Ok(receipt)
                                        if receipt.persistence == EventPersistence::Persisted => {}
                                    _ => break,
                                }
                            }
                        }
                        _ => {
                            tracing::warn!(target: "codeagent_sse_event_bus", "outbox_read_failed")
                        }
                    }
                    tokio::select! {
                        _ = cancellation.cancelled() => break,
                        _ = tokio::time::sleep(std::time::Duration::from_millis(100)) => {}
                    }
                }
            });
            context
                .defer("effect", move || async move {
                    worker.await.map_err(std::io::Error::other)
                })
                .map_err(std::io::Error::other)?;
        }
        context
            .provide(Arc::new(service))
            .map_err(std::io::Error::other)?;
        Ok(())
    }
}

struct SourceGate(Arc<dyn SseEventSource>);

impl ReplayGate for SourceGate {
    fn should_replay(&self, event: &ServerEvent) -> bool {
        self.0.should_replay(event)
    }
}
