//! MCP 问询这一组事件的公开投影。
//!
//! 问询由本插件发起，事件直接来自 `ElicitationRegistry`，不经过会话存储；这里只按
//! 事件外层的会话或工作区选择通知范围，属性沿用契约给出的对外字段名。

use cordis_plugin_sdk::PluginRunContext;
use core_runtime_services::public_events::{
    ErasedMapping, EventMapping, EventVisibility, Notification, NotificationScope,
    PublicEventMappingService,
};
use mcp_contracts::{ElicitationCompletedEvent, ElicitationRequestedEvent};

/// 在插件激活时登记问询的两个事件；传输适配器缺席时由调用方跳过。
pub(super) fn register(
    context: &PluginRunContext,
    registry: &PublicEventMappingService,
) -> std::io::Result<()> {
    registry.register(context, mappings())
}

fn mappings() -> Vec<ErasedMapping> {
    fn notification(
        event_type: &'static str,
        session_id: Option<String>,
        workspace: Option<String>,
        payload: serde_json::Value,
    ) -> Option<Notification> {
        let scope = match session_id {
            Some(session_id) => NotificationScope::Session { session_id },
            None => NotificationScope::Workspace {
                workspace: workspace?,
            },
        };
        Some(Notification {
            event_type,
            scope,
            parent_session_id: None,
            payload,
        })
    }
    let visibility = EventVisibility::Workspace;
    let requested = EventMapping::<ElicitationRequestedEvent>::new(
        "mcp_elicitation_requested",
        &["mcp.elicitation_request"],
        visibility,
        |event| {
            notification(
                "mcp.elicitation_request",
                event.session_id.clone(),
                event.workspace.clone(),
                event.properties.public_payload(),
            )
        },
    )
    .into();
    let completed = EventMapping::<ElicitationCompletedEvent>::new(
        "mcp_elicitation_completed",
        &["mcp.elicitation_complete"],
        visibility,
        |event| {
            notification(
                "mcp.elicitation_complete",
                event.session_id.clone(),
                event.workspace.clone(),
                event.properties.public_payload(),
            )
        },
    )
    .into();
    vec![requested, completed]
}
