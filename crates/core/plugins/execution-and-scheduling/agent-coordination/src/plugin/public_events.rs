//! 团队事件的公开投影：5 类 `team.*` 领域事件 → 同名客户端通知。
//!
//! 映射由本插件在激活时登记到公开事件映射服务；事件本身由 [`crate::team::TeamEventSink`] 发射，
//! 本模块不发射、不读业务存储，只把事件的 `properties` 摊平成通知。
//!
//! # 载荷
//!
//! 进程内事件的载荷是"领域信封 + wire 属性"：外层带 `uuid`/`type`/`timestamp`/`source`/
//! `session_id`，业务数据在 `properties`。通知载荷取的是 **`properties` 体**，不是外层：传输适配器
//! 投递时把载荷展开成帧里的 `properties`，客户端按 `core-wire` 的事件结构严格解码
//! （`deny_unknown_fields`）。把外层整只塞进载荷会让客户端多出未知字段。
//!
//! # 作用域
//!
//! 可见性按事件类型固定，一次登记只用一个取值；传输适配器在发布时还要求 scope 与可见性自洽
//! （`EventVisibility::allows`），因此"按载荷决定发哪条流"在这里做不到，也不该做：
//!
//! - 成员状态、成员档位、成员终止：`Workspace` + 会话 scope，路由取**信封的 `session_id`**
//!   （leader 会话），缺失时回退到 `properties.sessionID`；两者都没有时**丢弃**，不降级成进程
//!   事件——同一类型不能有两种可见性。
//! - 收件箱消息、团队删除：`Process` + 进程 scope，进入全局流。两者的载荷都没有可用的会话标识
//!   （`team.deleted` 的 `sessionID` 是可选字段，本实现的发射点保持缺省）。
//!
//! # 尚未接入的 8 类（TODO）
//!
//! 契约 crate 声明的另外 8 类没有发射点，因此**不登记**：公开事件目录是"客户端可能收到什么"的
//! 清单，登记一条永远不会到达的帧只会让订阅方白等。缺口与落地条件见契约 crate 的模块文档。

use cordis_plugin_sdk::PluginRunContext;
use core_domain_events::EventEnvelope;
use core_runtime_services::public_events::{
    ErasedMapping, EventMapping, EventVisibility, Notification, NotificationScope,
    PublicEventMappingService,
};

use agent_coordination_contracts::team::events::{
    EventTeamDeletedProperties, EventTeamInboxMessageProperties,
    EventTeamMemberModeChangedProperties, EventTeamMemberStatusChangedProperties,
    EventTeamMemberTerminatedProperties, TeamDeletedEvent, TeamInboxMessageEvent,
    TeamMemberModeChangedEvent, TeamMemberStatusChangedEvent, TeamMemberTerminatedEvent,
};

/// 在插件激活时登记 5 条团队事件映射；传输适配器缺席时由调用方跳过。
///
/// 登记失败只让整代装配失败：映射漏登记会让客户端静默收不到事件，比装配失败更难诊断。
pub(super) fn register(
    context: &PluginRunContext,
    registry: &PublicEventMappingService,
) -> std::io::Result<()> {
    registry.register(context, mappings())
}

/// 5 条映射，顺序与契约 crate 的 [`LIVE_TEAM_EVENT_NAMES`] 一致。
///
/// [`LIVE_TEAM_EVENT_NAMES`]: agent_coordination_contracts::team::events::LIVE_TEAM_EVENT_NAMES
fn mappings() -> Vec<ErasedMapping> {
    vec![
        EventMapping::<TeamMemberStatusChangedEvent>::new(
            "team_member_status_changed",
            &["team.member.status.changed"],
            EventVisibility::Workspace,
            status_changed,
        )
        .into(),
        EventMapping::<TeamMemberModeChangedEvent>::new(
            "team_member_mode_changed",
            &["team.member.mode.changed"],
            EventVisibility::Workspace,
            mode_changed,
        )
        .into(),
        EventMapping::<TeamMemberTerminatedEvent>::new(
            "team_member_terminated",
            &["team.member.terminated"],
            EventVisibility::Workspace,
            terminated,
        )
        .into(),
        EventMapping::<TeamInboxMessageEvent>::new(
            "team_inbox_message",
            &["team.inbox.message"],
            EventVisibility::Process,
            inbox_message,
        )
        .into(),
        EventMapping::<TeamDeletedEvent>::new(
            "team_deleted",
            &["team.deleted"],
            EventVisibility::Process,
            deleted,
        )
        .into(),
    ]
}

/// 成员状态变化：按 leader 会话路由；两个会话来源都缺失时丢弃（见模块文档的作用域说明）。
fn status_changed(
    payload: &EventEnvelope<EventTeamMemberStatusChangedProperties>,
) -> Option<Notification> {
    session_notification(
        "team.member.status.changed",
        routing_session(
            payload.session_id.clone(),
            payload.properties.session_id.clone(),
        ),
        &payload.properties,
    )
}

/// 成员档位变化：与状态变化同一套会话路由。
fn mode_changed(
    payload: &EventEnvelope<EventTeamMemberModeChangedProperties>,
) -> Option<Notification> {
    session_notification(
        "team.member.mode.changed",
        routing_session(
            payload.session_id.clone(),
            payload.properties.session_id.clone(),
        ),
        &payload.properties,
    )
}

/// 成员终止：与状态变化同一套会话路由。
fn terminated(
    payload: &EventEnvelope<EventTeamMemberTerminatedProperties>,
) -> Option<Notification> {
    session_notification(
        "team.member.terminated",
        routing_session(
            payload.session_id.clone(),
            payload.properties.session_id.clone(),
        ),
        &payload.properties,
    )
}

/// 收件箱消息：载荷没有会话标识，走进程级全局流。
fn inbox_message(payload: &EventEnvelope<EventTeamInboxMessageProperties>) -> Option<Notification> {
    process_notification("team.inbox.message", &payload.properties)
}

/// 团队删除：删除之后不再依赖 leader 会话，走进程级全局流。
fn deleted(payload: &EventEnvelope<EventTeamDeletedProperties>) -> Option<Notification> {
    process_notification("team.deleted", &payload.properties)
}

/// 路由用的会话标识：信封的 `session_id` 是首选（发布方填的路由事实），
/// 缺失时回退到 `properties.sessionID`（契约字段），两者都没有就是 `None`。
fn routing_session(
    envelope_session: Option<String>,
    properties_session: Option<String>,
) -> Option<String> {
    envelope_session.or(properties_session)
}

/// 会话级通知：`session_id` 缺失时返回 `None`（丢弃），不可降级成进程事件。
fn session_notification(
    event_type: &'static str,
    session_id: Option<String>,
    properties: &impl serde::Serialize,
) -> Option<Notification> {
    let session_id = session_id?;
    Some(Notification {
        event_type,
        scope: NotificationScope::Session { session_id },
        parent_session_id: None,
        payload: serde_json::to_value(properties).ok()?,
    })
}

/// 进程级通知：进入全局流。
fn process_notification(
    event_type: &'static str,
    properties: &impl serde::Serialize,
) -> Option<Notification> {
    Some(Notification {
        event_type,
        scope: NotificationScope::Process,
        parent_session_id: None,
        payload: serde_json::to_value(properties).ok()?,
    })
}

#[cfg(test)]
#[path = "../../tests/unit/plugin/public_events/tests.rs"]
mod tests;
