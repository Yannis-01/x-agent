//! 权限插件发出的会话权限模式、规则和额外工作目录通知的公开投影。
//!
//! 三类事实都由本插件直接发出：模式切换和规则变更带统一外层，额外工作目录沿用原有的
//! 属性结构；这里按事件外层的会话或工作区选择通知范围，载荷只带属性。

use crate::contracts::services::permission::events::{
    PermissionRulesUpdated, PermissionSessionModeChanged, WorkingDirectoriesUpdated,
};
use core_runtime_services::public_events::{
    ErasedMapping, EventMapping, EventVisibility, Notification, NotificationScope,
    PublicEventMappingService,
};
use cordis_plugin_sdk::PluginRunContext;
use permission_contracts::events::EventEnvelope;

/// 在插件激活时登记权限事实的公开投影；传输适配器缺席时由调用方跳过。
pub(super) fn register(
    context: &PluginRunContext,
    registry: &PublicEventMappingService,
) -> std::io::Result<()> {
    registry.register(context, mappings())
}

fn mappings() -> Vec<ErasedMapping> {
    fn notification<P: serde::Serialize>(
        event_type: &'static str,
        event: &EventEnvelope<P>,
    ) -> Option<Notification> {
        let session_id = event.session_id.clone()?;
        Some(Notification {
            event_type,
            scope: NotificationScope::Session { session_id },
            parent_session_id: None,
            payload: serde_json::to_value(&event.properties).ok()?,
        })
    }
    let visibility = EventVisibility::Workspace;
    // 会话权限模式切换。
    let mode_changed = EventMapping::<PermissionSessionModeChanged>::new(
        "permission_mode_changed",
        &["permission.mode_changed"],
        visibility,
        |event| notification("permission.mode_changed", event),
    )
    .into();
    // 规则变更：会话级规则更新发给该会话；工作区级规则更新没有会话，发给这个工作区下
    // 当前已绑定的每个会话，各带自己的会话标识。
    let rules_updated = EventMapping::<PermissionRulesUpdated>::new(
        "permission_rules_updated",
        &["permission.rules_updated"],
        visibility,
        |event| {
            let payload = serde_json::to_value(&event.properties).ok()?;
            let scope = match event.session_id.clone() {
                Some(session_id) => NotificationScope::Session { session_id },
                None => NotificationScope::Workspace {
                    workspace: event.workspace.clone()?,
                },
            };
            Some(Notification {
                event_type: "permission.rules_updated",
                scope,
                parent_session_id: None,
                payload,
            })
        },
    )
    .into();
    // 保留远端新增事件：声明输出类型并沿已有会话 Scope 路由，由发送插件完成格式转换。
    let directories_updated = EventMapping::<WorkingDirectoriesUpdated>::new(
        "working_directories_updated",
        &["working_directories.updated"],
        visibility,
        move |properties| {
            Some(Notification {
                event_type: "working_directories.updated",
                scope: NotificationScope::Session {
                    session_id: properties.session_id.clone(),
                },
                parent_session_id: None,
                payload: serde_json::to_value(properties).ok()?,
            })
        },
    )
    .into();
    vec![mode_changed, rules_updated, directories_updated]
}
