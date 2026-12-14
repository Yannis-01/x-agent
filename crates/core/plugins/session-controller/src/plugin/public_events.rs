//! `session.status` 的公开投影：会话控制器发布状态事实，这里只按会话路由。

use cordis_plugin_sdk::PluginRunContext;
use core_runtime_services::public_events::{
    ErasedMapping, EventMapping, EventVisibility, Notification, NotificationScope,
    PublicEventMappingService,
};
use core_wire::events::session::EventSessionStatus;

use crate::SessionStatusEvent;

/// 在插件激活时登记状态事件的公开投影；传输适配器缺席时由调用方跳过。
pub(super) fn register(
    context: &PluginRunContext,
    registry: &PublicEventMappingService,
) -> std::io::Result<()> {
    registry.register(context, mappings())
}

fn mappings() -> Vec<ErasedMapping> {
    vec![
        EventMapping::<SessionStatusEvent>::new(
            "session_status",
            &["session.status"],
            EventVisibility::Workspace,
            notification,
        )
        .into(),
    ]
}

fn notification(payload: &EventSessionStatus) -> Option<Notification> {
    Some(Notification {
        event_type: "session.status",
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
