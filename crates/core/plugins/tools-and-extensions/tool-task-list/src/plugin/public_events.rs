//! `todo.updated` 的公开投影。
//!
//! 待办与任务列表只存在于工具插件的内存与任务目录，变更由工具插件直接发出，
//! 不经过会话存储；只沿会话已有的 Scope 绑定发布。

use cordis_plugin_sdk::PluginRunContext;
use core_runtime_services::public_events::{
    ErasedMapping, EventMapping, EventVisibility, Notification, NotificationScope,
    PublicEventMappingService,
};

use crate::TodoUpdated;

/// 在插件激活时登记待办事件；传输适配器缺席时由调用方跳过。
pub(super) fn register(
    context: &PluginRunContext,
    registry: &PublicEventMappingService,
) -> std::io::Result<()> {
    registry.register(context, mappings())
}

fn mappings() -> Vec<ErasedMapping> {
    vec![
        EventMapping::<TodoUpdated>::new(
            "todo_updated",
            &["todo.updated"],
            EventVisibility::Workspace,
            |properties| {
                let session_id = properties.session_id.clone();
                Some(Notification {
                    event_type: "todo.updated",
                    scope: NotificationScope::Session { session_id },
                    parent_session_id: None,
                    payload: serde_json::to_value(properties).ok()?,
                })
            },
        )
        .into(),
    ]
}
