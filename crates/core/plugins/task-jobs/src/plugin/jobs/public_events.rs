//! `task.*` 事件的公开投影。
//!
//! 任务状态只存在于进程内的注册表，事件直接来自后台任务插件，不经过会话存储；
//! 公开适配器按会话已有的 Scope 绑定路由，缺少绑定时不降级为全局事件。

use cordis_plugin_sdk::PluginRunContext;
use core_runtime_services::public_events::{
    ErasedMapping, EventMapping, EventVisibility, Notification, NotificationScope,
    PublicEventMappingService,
};
use task_jobs_contracts::TaskEventRouting;

use super::{
    SETTLED_AT_FIELD, TaskNotification, TaskNotificationProperties, TaskProgress, TaskStarted,
};

/// 在插件激活时登记任务三事件；传输适配器缺席时由调用方跳过。
pub(super) fn register(
    context: &PluginRunContext,
    registry: &PublicEventMappingService,
) -> std::io::Result<()> {
    registry.register(context, mappings())
}

/// 只在进程内传递、SDK 类型不认识的属性：公开投影时一律剥掉。
///
/// 它们是终态载荷上的宿主侧事实（例如结算时刻），消费方（运行时）需要，但对外的
/// `EventTask*Properties` 开着 `deny_unknown_fields` 且没有这些字段。契约补齐后应当删除。
const INTERNAL_ATTRIBUTES: &[&str] = &[SETTLED_AT_FIELD];

/// `task.*` 事件对外的属性：去掉只在进程内传递的 `_jobs_*` 路由、投递提示与内部属性。
fn task_event_public_payload<E: serde::Serialize>(properties: &E) -> Option<serde_json::Value> {
    let mut value = serde_json::to_value(properties).ok()?;
    let map = value.as_object_mut()?;
    map.remove(TaskEventRouting::PARENT_FIELD);
    map.remove(TaskEventRouting::ACKNOWLEDGED_FIELD);
    for field in INTERNAL_ATTRIBUTES {
        map.remove(*field);
    }
    Some(value)
}

/// 只有 `task.started` 声明了的登记属性：公开投影时从其余 `task.*` 事件上剥掉。
///
/// 登记属性是**一份** map，登记簿在 started 与 notification 上都原样展平；而 SDK 的
/// `EventTaskNotificationProperties` / `EventTaskProgressProperties` 开着
/// `deny_unknown_fields` 且没有这些字段。同一条属性原样带出会让终态事件不可解析，所以在公开
/// 投影这一步按事件类型裁掉。
///
/// 契约在 CodeAgentContracts 给这两类事件补齐字段之后，这张表与 [`without_started_only`] 的
/// 调用点应当一起删除。
const STARTED_ONLY_ATTRIBUTES: &[&str] = &["parent_agent_id"];

/// 从公开载荷上剥掉 [`STARTED_ONLY_ATTRIBUTES`] 里的键；键不存在时原样返回。
fn without_started_only(mut payload: serde_json::Value) -> serde_json::Value {
    if let Some(map) = payload.as_object_mut() {
        for key in STARTED_ONLY_ATTRIBUTES {
            map.remove(*key);
        }
    }
    payload
}

/// `task.notification` 的公开载荷：在通用裁剪之外再去掉 started-only 属性。
///
/// 收成具名函数而不是在闭包里内联，是为了让“终态事件不带这些键”能被单测直接钉住（闭包本身只
/// 负责选 Scope 与事件名）。
fn task_notification_payload(properties: &TaskNotificationProperties) -> Option<serde_json::Value> {
    Some(without_started_only(task_event_public_payload(properties)?))
}

fn mappings() -> Vec<ErasedMapping> {
    fn notification(
        event_type: &'static str,
        session_id: String,
        parent_session_id: Option<String>,
        payload: serde_json::Value,
    ) -> Option<Notification> {
        // 后台任务携带会话身份，发送口由业务生命周期预先建立。
        let scope = NotificationScope::Session { session_id };
        Some(Notification {
            event_type,
            scope,
            parent_session_id,
            payload,
        })
    }
    let started = EventMapping::<TaskStarted>::new(
        "task_started",
        &["task.started"],
        EventVisibility::Workspace,
        move |event| {
            notification(
                "task.started",
                event.properties.session_id.clone(),
                event.properties.routing.parent_session_id.clone(),
                task_event_public_payload(&event.properties)?,
            )
        },
    )
    .into();
    let progress = EventMapping::<TaskProgress>::new(
        "task_progress",
        &["task.progress"],
        EventVisibility::Workspace,
        move |event| {
            notification(
                "task.progress",
                event.properties.session_id.clone(),
                event.properties.routing.parent_session_id.clone(),
                task_event_public_payload(&event.properties)?,
            )
        },
    )
    .into();
    let completed = EventMapping::<TaskNotification>::new(
        "task_notification",
        &["task.notification"],
        EventVisibility::Workspace,
        move |event| {
            notification(
                "task.notification",
                event.properties.session_id.clone(),
                event.properties.routing.parent_session_id.clone(),
                // 终态事件不声明 started-only 属性，带出去会让严格消费方解析失败。
                task_notification_payload(&event.properties)?,
            )
        },
    )
    .into();
    vec![started, progress, completed]
}

#[cfg(test)]
#[path = "../../../tests/unit/public_events/tests.rs"]
mod tests;
