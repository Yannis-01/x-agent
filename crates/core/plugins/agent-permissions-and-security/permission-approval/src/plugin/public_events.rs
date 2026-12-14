//! 审批插件发出的权限通知的公开投影。
//!
//! 审批请求、到期、终态和长期授权结果由本插件发出；这里按事件外层的会话标识选择通知
//! 范围，载荷沿用契约的 snake_case 字段名。工具调用所属的消息经会话服务的公开消息视图
//! 补全，不再依赖组合根的进程内缓存。

use context_management_contracts::SessionId;
use context_management_contracts::session::service::session::SessionService;
use context_management_contracts::session::{MessageBlock, MessageExt};
use core_runtime_services::public_events::{
    ErasedMapping, EventMapping, EventVisibility, Notification, NotificationScope,
    PublicEventMappingService,
};
use cordis_plugin_sdk::{
    Context, PluginRunContext, ServiceVisibility, sdk::PropertyContextExt,
};
use permission_contracts::events::{
    EventEnvelope, PermissionRequestAsked, PermissionRequestAskedProperties,
    PermissionRequestEffectResolved, PermissionRequestResolved, PermissionRequestTimedOut,
};
use permission_contracts::permission_routing_session_id;

/// 在插件激活时登记审批事件的公开投影；传输适配器缺席时由调用方跳过。
pub(super) fn register(
    context: &PluginRunContext,
    registry: &PublicEventMappingService,
) -> std::io::Result<()> {
    registry.register(context, mappings(context.context().clone()))
}

fn mappings(context: Context) -> Vec<ErasedMapping> {
    let visibility = EventVisibility::Workspace;
    // 审批请求提出：按调用标识补全消息标识。
    let asked = EventMapping::<PermissionRequestAsked>::new(
        "permission_asked",
        &["permission.asked"],
        visibility,
        move |event: &EventEnvelope<PermissionRequestAskedProperties>| {
            // 工具定位信息属于发起询问的子会话，按事件的原始会话补全。
            let origin_session_id = event.session_id.clone()?;
            let mut properties = event.properties.clone();
            complete_message_id(&context, &origin_session_id, &mut properties);
            // 子代理的询问按继承树根节点路由到父会话；根节点自己发起的询问保持原会话。
            let notification_session_id = properties
                .inheritance_tree
                .as_ref()
                .and_then(permission_contracts::subagent_root_agent_id)
                .map_or(origin_session_id, |root_id| root_id.as_str().to_owned());
            Some(Notification {
                event_type: "permission.asked",
                scope: NotificationScope::Session {
                    session_id: notification_session_id,
                },
                parent_session_id: None,
                payload: serde_json::to_value(&properties).ok()?,
            })
        },
    )
    .into();
    // 审批请求到期。
    let timeout = EventMapping::<PermissionRequestTimedOut>::new(
        "permission_timeout",
        &["permission.timeout"],
        visibility,
        |event| {
            routed_session_notification(
                "permission.timeout",
                event,
                permission_routing_session_id(event.properties.inheritance_tree.as_ref()),
            )
        },
    )
    .into();
    // 审批请求结束：用户回复、拒绝、到期或取消。
    let replied = EventMapping::<PermissionRequestResolved>::new(
        "permission_replied",
        &["permission.replied"],
        visibility,
        |event| {
            routed_session_notification(
                "permission.replied",
                event,
                permission_routing_session_id(event.properties.inheritance_tree.as_ref()),
            )
        },
    )
    .into();
    // 长期授权结果：用户选择“始终允许”后，再发一条带实际生效回复的回复事件。
    let effect_resolved = EventMapping::<PermissionRequestEffectResolved>::new(
        "permission_effect_resolved",
        &["permission.replied"],
        visibility,
        |event| {
            routed_session_notification(
                "permission.replied",
                event,
                permission_routing_session_id(event.properties.inheritance_tree.as_ref()),
            )
        },
    )
    .into();
    vec![asked, timeout, replied, effect_resolved]
}

/// 审批终态事件按继承树根节点路由；没有继承树或根节点自己发起时保持原会话。
fn routed_session_notification<P>(
    event_type: &'static str,
    event: &EventEnvelope<P>,
    routing_session_id: Option<&str>,
) -> Option<Notification>
where
    P: serde::Serialize,
{
    let origin_session_id = event.session_id.clone()?;
    let session_id = routing_session_id
        .map(str::to_owned)
        .unwrap_or(origin_session_id);
    Some(Notification {
        event_type,
        scope: NotificationScope::Session { session_id },
        parent_session_id: None,
        payload: serde_json::to_value(&event.properties).ok()?,
    })
}

/// 事件已经带有消息标识时保持原值；只有调用标识存在且消息标识缺失时才查询会话消息。
fn complete_message_id(
    context: &Context,
    session_id: &str,
    properties: &mut PermissionRequestAskedProperties,
) {
    let Some(call_id) = properties.call_id.as_deref() else {
        return;
    };
    if properties.message_id.is_none() {
        properties.message_id = message_for_tool_call(context, session_id, call_id);
    }
}

/// 发起指定工具调用的助手消息 ID；会话服务缺席或会话不可读时保持缺失。
fn message_for_tool_call(context: &Context, session_id: &str, call_id: &str) -> Option<String> {
    // 按发布可见性做一次性查找，不把会话服务声明为依赖：声明后会在它晚发布时
    // 重启本插件，内存里的待审批请求随之丢失。
    let service = context
        .reflect()
        .get::<SessionService>(ServiceVisibility::Published)
        .ok()?;
    let service = service?;
    let view = service
        .api
        .get_session_messages(&SessionId::from(session_id), None)
        .ok()?;
    view.messages.iter().find_map(|message| {
        message.blocks().iter().find_map(|block| match block {
            MessageBlock::ToolUse { id, .. } if id.as_str() == call_id => {
                Some(message.head().id.0.clone())
            }
            _ => None,
        })
    })
}
