//! 会话队列的 Cordis 挂载、公开映射和生命周期。
use crate::{events::Notice, state::Store};
use agent_runtime_contracts::services::execution_and_scheduling::events::{
    EventEnvelope, EventVisibility, SOURCE,
};
use context_management_contracts::{
    SessionEventEnvelope,
    session::service::{SessionClosedEvent, SessionCreatedEvent, SessionStateRestoredEvent},
};
use cordis_plugin_sdk::{
    CallbackError, Event, InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext, Service,
};
use core_runtime_services::public_events::{
    ErasedMapping, EventDelivery, EventMapping, PublicEventMappingService,
};
use session_state_contracts::*;
use std::{convert::Infallible, io, sync::Arc};

mod factory;
pub use factory::SessionStatePlugin;

impl Plugin for SessionStatePlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    /// 使用服务名作为插件标识。
    fn name(&self) -> &str {
        SessionStateService::NAME
    }

    /// 本插件无需配置。
    fn prepare(&self, _: ()) -> Result<(), Infallible> {
        Ok(())
    }

    /// 纯内存部署允许缺少持久日志和公开映射。
    fn inject(&self, _: &()) -> InjectSpec {
        InjectSpec::none()
            .optional::<QueueRecoveryService>()
            .optional::<PublicEventMappingService>()
    }

    /// 加载阻挡标记并注册映射和生命周期回调，最后提供服务。
    async fn apply(&self, ctx: PluginRunContext, _: &()) -> io::Result<()> {
        let recovery = ctx
            .service_snapshot::<QueueRecoveryService>()
            .ok()
            .map(|r| r.0.clone());
        let publisher = ctx.clone();
        let dispatcher = ctx.clone();
        let state = Store::new(recovery, move |notice| publish(&publisher, notice))
            .map_err(io::Error::other)?
            .with_work_cancel_dispatch(Arc::new(move |request| {
                let dispatcher = dispatcher.clone();
                Box::pin(async move {
                    dispatcher
                        .waterfall::<WorkCancelWaterfall, _, _>(
                            request.clone(),
                            |request| async move {
                                Ok::<WorkCancelDecision, CallbackError>(match request.action {
                                    WorkCancelAction::SettleRemoved => WorkCancelDecision::Settled,
                                    WorkCancelAction::CancelUnconfirmed => {
                                        WorkCancelDecision::NotFound
                                    }
                                })
                            },
                        )
                        .await
                        .map_err(|_| StateError::Unavailable)
                })
            }));
        if let Ok(registry) = ctx.service_snapshot::<PublicEventMappingService>() {
            registry.register(&ctx, public_event_mappings())?;
        }
        let created = state.clone();
        ctx.on(
            Listener::<SessionCreatedEvent>::observer(move |_, envelope| {
                if let Err(error) = created.register_session(&envelope.session_id()) {
                    tracing::warn!(%error, "登记新会话状态失败");
                }
                async { Ok(()) }
            })
            .options(ListenerOptions::global()),
        )
        .map_err(io::Error::other)?;
        let closing = state.clone();
        ctx.on(
            Listener::<SessionClosedEvent>::observer(move |_, envelope| {
                if let Err(error) = closing.close(&envelope.session_id()) {
                    agent_telemetry::event!(Warn, "关闭会话队列失败");
                    tracing::warn!(%error,"关闭会话队列失败");
                }
                async { Ok(()) }
            })
            .options(ListenerOptions::global()),
        )
        .map_err(io::Error::other)?;
        let restoring = state.clone();
        ctx.on(
            Listener::<SessionStateRestoredEvent>::observer(move |_, envelope| {
                if let Err(error) = restoring.register_session(&envelope.session_id()) {
                    tracing::warn!(%error, "登记恢复会话状态失败");
                }
                if let Err(error) = restoring.reopen(&envelope.session_id()) {
                    agent_telemetry::event!(Warn, "会话队列仍被隔离");
                    tracing::warn!(%error,"会话队列仍被隔离");
                }
                async { Ok(()) }
            })
            .options(ListenerOptions::global()),
        )
        .map_err(io::Error::other)?;
        let retiring = state.clone();
        ctx.defer(
            "retire session queue",
            move || async move { retiring.retire() },
        )
        .map_err(io::Error::other)?;
        ctx.provide(Arc::new(SessionStateService {
            api: Box::new(state),
        }))
        .map_err(io::Error::other)?;
        Ok(())
    }
}

/// 只公开客户等待区和确认事实。
pub fn public_event_mappings() -> Vec<ErasedMapping> {
    vec![
        EventMapping::<QueueSnapshotEvent>::envelope_typed(EventDelivery::Instance).into(),
        EventMapping::<QueueConsumedEvent>::envelope_typed(EventDelivery::Instance).into(),
    ]
}

/// 为一条客户事件分配独立标识并沿用原有可见性。
fn envelope<T>(name: &str, sid: String, properties: T) -> EventEnvelope<T> {
    EventEnvelope::new(
        uuid::Uuid::now_v7().to_string(),
        name,
        // EventJournal 要求 UTC、固定三位毫秒和 Z 后缀。
        chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        properties,
    )
    // SDK 以原 Runtime 来源筛选这两类公开事件。
    .with_source(SOURCE)
    .with_session_id(sid)
    .with_visibility(EventVisibility::Public)
}

/// 发送已登记的单条通知，投递失败不回滚业务。
fn publish(ctx: &PluginRunContext, notice: Notice) {
    let result = match notice {
        Notice::Snapshot(event) => ctx.emit::<QueueSnapshotEvent>(envelope(
            QueueSnapshotEvent::NAME,
            event.session_id.clone(),
            event,
        )),
        Notice::Consumed(event) => ctx.emit::<QueueConsumedEvent>(envelope(
            QueueConsumedEvent::NAME,
            event.session_id.clone(),
            event,
        )),
        Notice::Ready(event) => ctx.emit::<SessionWorkReadyEvent>(event),
        Notice::Status(event) => ctx.emit::<SessionStatusChangedEvent>(event),
    };
    if let Err(error) = result {
        agent_telemetry::event!(Warn, "会话队列通知投递失败");
        tracing::warn!(%error,"会话队列通知投递失败");
    }
}

#[cfg(test)]
#[path = "../tests/unit/envelope.rs"]
mod tests;
