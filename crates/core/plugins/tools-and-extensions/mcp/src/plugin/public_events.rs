//! MCP 客户端发布的对外事件的公开投影：问询的两个事件和工具列表变化的事件。
//!
//! 问询由本插件发起，事件直接来自 `ElicitationRegistry`，不经过会话存储；这里按
//! 事件外层的会话或工作区选择通知范围，属性沿用契约给出的对外字段名。
//! 工具列表的变化不属于任何会话，直接发给订阅了服务所在工作区的客户端。

use cordis_plugin_sdk::PluginRunContext;
use core_runtime_services::event_scopes::{EventScopeRegistry, EventScopesService};
use core_runtime_services::public_events::{
    ErasedMapping, EventMapping, EventVisibility, Notification, NotificationScope,
    PublicEventMappingService,
};
use mcp_contracts::{ElicitationCompletedEvent, ElicitationRequestedEvent, ToolsChangedEvent};
use std::sync::Arc;

/// 在插件激活时登记 MCP 的三个对外事件；传输适配器缺席时由调用方跳过。
/// `scopes` 是作用域登记处，工具列表变化的事件经它取得工作区的绑定；缺席时退回到
/// 按工作区里的会话转发。
pub(super) fn register(
    context: &PluginRunContext,
    registry: &PublicEventMappingService,
    scopes: Option<EventScopesService>,
) -> std::io::Result<()> {
    registry.register(context, mappings(scopes.map(|service| service.0)))
}

fn mappings(scopes: Option<Arc<dyn EventScopeRegistry>>) -> Vec<ErasedMapping> {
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
    let tools_changed = EventMapping::<ToolsChangedEvent>::new(
        "mcp_tools_changed",
        &["mcp.tools.changed"],
        visibility,
        move |event| {
            let workspace = event.workspace.as_deref()?;
            // 连接是整个进程共用的，这个事件不属于任何会话：绑定到工作区本身，
            // 只订阅了这个目录、还没有创建会话的客户端也能收到。
            let scope = match &scopes {
                Some(scopes) => NotificationScope::Binding(scopes.workspace(workspace).ok()?),
                None => NotificationScope::Workspace {
                    workspace: workspace.to_owned(),
                },
            };
            Some(Notification {
                event_type: "mcp.tools.changed",
                scope,
                parent_session_id: None,
                payload: event.properties.public_payload(),
            })
        },
    )
    .into();
    vec![requested, completed, tools_changed]
}
