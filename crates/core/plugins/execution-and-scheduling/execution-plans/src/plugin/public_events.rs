//! `session.goal.updated` 的公开投影：目标写入成功后按会话路由，载荷沿用契约结构。

use cordis_plugin_sdk::PluginRunContext;
use core_runtime_services::public_events::{
    ErasedMapping, EventMapping, EventVisibility, Notification, NotificationScope,
    PublicEventMappingService,
};
use goal_contracts::{EventSessionGoalUpdated, SessionGoalUpdatedEvent};

/// 在插件激活时登记目标更新事件的公开投影；传输适配器缺席时由调用方跳过。
pub(super) fn register(
    context: &PluginRunContext,
    registry: &PublicEventMappingService,
) -> std::io::Result<()> {
    registry.register(context, mappings())
}

fn mappings() -> Vec<ErasedMapping> {
    vec![
        EventMapping::<SessionGoalUpdatedEvent>::new(
            "session_goal_updated",
            &["session.goal.updated"],
            EventVisibility::Workspace,
            notification,
        )
        .into(),
    ]
}

fn notification(payload: &EventSessionGoalUpdated) -> Option<Notification> {
    Some(Notification {
        event_type: "session.goal.updated",
        scope: NotificationScope::Session {
            session_id: payload.properties.session_id.clone(),
        },
        parent_session_id: None,
        payload: serde_json::to_value(&payload.properties).ok()?,
    })
}

#[cfg(test)]
#[path = "../../tests/unit/plugin/public_events/tests.rs"]
mod tests;
