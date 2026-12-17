//! 接收已绑定作用域的公开事件，保存日志并提供 SSE 订阅。

mod bus;
mod catalog;
mod encode;
mod epoch;
mod ingress;
mod routing;
mod service;
mod sse_stream;
mod write_queue;

pub use bus::{BROADCAST_CAPACITY, EventBus, EventBusOptions, EventListener, WriteQueueStats};
pub use catalog::{EventVisibility, PublicEventCatalog};
pub use ingress::AcceptedProgress;
pub use routing::EventRouting;
pub use sse_stream::{
    DEFAULT_HEARTBEAT_INTERVAL_MS, SseStreamOptions, Termination, create_global_sse_stream,
    create_instance_sse_stream,
};

use agent_runtime_contracts::services::execution_and_scheduling::events::{
    LiveToolPhaseEvent, LiveTokenEvent, LlmBlockReceivedEvent, LlmChunkReceivedEvent,
    ToolCallCompletedEvent, ToolCallFileEditedEvent, ToolCallFileWatcherUpdatedEvent,
    ToolCallProgressEvent,
};
use cordis_plugin_sdk::{InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext, Service};
pub use core_runtime_services::event_scopes::CATALOG_UPDATED;
use core_runtime_services::event_scopes::{EventScopesService, PublicEventRequested};
pub use service::{SseEventBusService, StreamLimits};
use std::{convert::Infallible, sync::Arc};

pub type OutputConverter = Arc<
    dyn Fn(
            &sdk_integration_contracts::services::sse_output::SseOutputFrame,
        ) -> Result<
            sdk_integration_contracts::services::sse_output::SseWireFrame,
            sdk_integration_contracts::services::sse_output::SseOutputError,
        > + Send
        + Sync,
>;

/// 日志和宿主签发的作用域目录。
#[derive(Clone, Default)]
pub struct SseEventBusConfig {
    pub catalog: PublicEventCatalog,
    /// 总线上下文规则。
    pub options: EventBusOptions,
    /// 业务作用域由宿主提前建立；组件测试可以省略。
    pub scopes: Option<Arc<EventScopesService>>,
    pub output: Option<OutputConverter>,
}

/// 挂载后发布 `SseEventBusService`，监听宿主签发的作用域。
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

    fn inject(&self, config: &Self::Input) -> InjectSpec {
        let injection = if config.scopes.is_some() {
            InjectSpec::none().require::<EventScopesService>()
        } else {
            InjectSpec::none()
        };
        if config.output.is_some() {
            injection.require::<sdk_integration_contracts::services::sse_output::SseOutputService>()
        } else {
            injection
        }
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let options = config.options.clone();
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
        let service = SseEventBusService::new(bus)
            .with_catalog(config.catalog.clone())
            .with_output(config.output.clone());
        if let Some(scopes) = config.scopes.clone() {
            // 类型化领域事件的接收侧：业务只发布，总线定归属并落盘。
            let chunk_scopes = scopes.clone();
            let chunk_service = service.clone();
            context
                .on(Listener::<LlmChunkReceivedEvent>::observer_sync(
                    move |_, event| {
                        ingress::chunk(&chunk_scopes, &chunk_service, &event);
                        Ok(())
                    },
                ))
                .map_err(std::io::Error::other)?;
            let block_scopes = scopes.clone();
            let block_service = service.clone();
            context
                .on(Listener::<LlmBlockReceivedEvent>::observer_sync(
                    move |_, event| {
                        ingress::block(&block_scopes, &block_service, &event);
                        Ok(())
                    },
                ))
                .map_err(std::io::Error::other)?;
            let tool_scopes = scopes.clone();
            let tool_service = service.clone();
            context
                .on(Listener::<ToolCallCompletedEvent>::observer_sync(
                    move |_, event| {
                        ingress::tool_completed(&tool_scopes, &tool_service, &event);
                        Ok(())
                    },
                ))
                .map_err(std::io::Error::other)?;
            // 工具进度与文件变更：同样只发布类型化事件，接收侧定归属。
            let progress_scopes = scopes.clone();
            let progress_service = service.clone();
            context
                .on(Listener::<ToolCallProgressEvent>::observer_sync(
                    move |_, event| {
                        ingress::tool_progress(&progress_scopes, &progress_service, &event);
                        Ok(())
                    },
                ))
                .map_err(std::io::Error::other)?;
            let file_edited_scopes = scopes.clone();
            let file_edited_service = service.clone();
            context
                .on(Listener::<ToolCallFileEditedEvent>::observer_sync(
                    move |_, event| {
                        ingress::file_edited(&file_edited_scopes, &file_edited_service, &event);
                        Ok(())
                    },
                ))
                .map_err(std::io::Error::other)?;
            let file_watcher_scopes = scopes.clone();
            let file_watcher_service = service.clone();
            context
                .on(Listener::<ToolCallFileWatcherUpdatedEvent>::observer_sync(
                    move |_, event| {
                        ingress::file_watcher_updated(
                            &file_watcher_scopes,
                            &file_watcher_service,
                            &event,
                        );
                        Ok(())
                    },
                ))
                .map_err(std::io::Error::other)?;
            // 模型实时流：宿主只发布类型化事件，接收边界投影落盘。
            let live_scopes = scopes.clone();
            let live_service = service.clone();
            context
                .on(Listener::<LiveTokenEvent>::observer_sync(move |_, event| {
                    ingress::live_token(&live_scopes, &live_service, &event);
                    Ok(())
                }))
                .map_err(std::io::Error::other)?;
            let phase_scopes = scopes.clone();
            let phase_service = service.clone();
            context
                .on(Listener::<LiveToolPhaseEvent>::observer_sync(move |_, event| {
                    ingress::live_tool_phase(&phase_scopes, &phase_service, &event);
                    Ok(())
                }))
                .map_err(std::io::Error::other)?;
            let bridge_context = context.clone();
            let bridge_service = service.clone();
            let registration = scopes
                .0
                .observe(Arc::new(move |binding| {
                    let observer = bridge_context
                        .with_event_namespace(binding.namespace())
                        .map_err(|error| error.to_string())?
                        .with_event_scope(binding.scope().clone())
                        .map_err(|error| error.to_string())?;
                    let workspace = binding.origin().workspace.clone();
                    let service = bridge_service.clone();
                    observer
                        .on(
                            Listener::<PublicEventRequested>::observer_sync(move |_, request| {
                                let receipt = if request.origin.workspace != workspace {
                                    Err(core_contracts::sse_event::EventAppendError::InvalidContext)
                                } else {
                                    service.accept_sync(
                                        workspace.clone(),
                                        request.publication_key.clone(),
                                        request.issued_at,
                                        request.input.clone(),
                                    )
                                };
                                request.acknowledge(receipt);
                                Ok(())
                            })
                            .options(ListenerOptions::scoped()),
                        )
                        .map_err(|error| error.to_string())?;
                    Ok(())
                }))
                .map_err(std::io::Error::other)?;
            context
                .defer("effect", move || async move {
                    drop(registration);
                    Ok::<(), Infallible>(())
                })
                .map_err(std::io::Error::other)?;
        }
        context
            .provide(Arc::new(service))
            .map_err(std::io::Error::other)?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "../../tests/unit/plugin/sse_event_bus/mixed_replay.rs"]
mod mixed_replay_tests;
