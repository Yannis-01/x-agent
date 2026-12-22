//! 团队事件的公开登记：5 类 `team.*` 领域事件全部按注册器形态登记。
//!
//! 事件本身由 [`crate::team::TeamEventSink`] 发射，这里只声明「这个事件发 SSE 与发送
//! 范围」：登记即声明，路由由信封外层推导，载荷原样透传，本模块不发射、不读业务
//! 存储、不写投影。对外的 wire 属性体与 `sessionID` 注入在读侧翻译表完成
//! （`sdk-integration/…/conversions/team.rs`）。
//!
//! # 发送范围
//!
//! - 成员状态、成员档位、成员终止：实例级。信封外层带团队的 leader 会话，按它路由；
//!   调用点拿不到 leader 会话时发射出口保持静默（不发事件）——旧公开投影「丢弃而
//!   不是降级成进程事件」的语义迁到了发射点，因为信封路径的路由只认外层字段。
//! - 收件箱消息、团队删除：全局发。两者的载荷没有会话标识（`team.deleted` 的
//!   `sessionID` 是可选字段，本实现的发射点保持缺省），进程级信封记录进全局流、
//!   并按统一入口的目标 8 语义对每个工作区视图各见一份（旧闭包记录只进全局流，
//!   新记录因此也会出现在实例流上——这是全局发的既定语义）。
//!
//! # 尚未接入的 8 类（TODO）
//!
//! 契约 crate 声明的另外 8 类没有发射点，因此**不登记**：公开事件目录是"客户端可能
//! 收到什么"的清单，登记一条永远不会到达的帧只会让订阅方白等。缺口与落地条件见
//! 契约 crate 的模块文档。

use cordis_plugin_sdk::PluginRunContext;
use core_runtime_services::public_events::{
    ErasedMapping, EventDelivery, EventMapping, PublicEventMappingService,
};

use agent_team_contracts::team::events::{
    TeamDeletedEvent, TeamInboxMessageEvent, TeamMemberModeChangedEvent,
    TeamMemberStatusChangedEvent, TeamMemberTerminatedEvent, TeamModeSetRequestEvent,
    TeamPermissionRequestEvent, TeamPermissionResponseEvent, TeamPermissionUpdateEvent,
    TeamPlanApprovalRequestEvent, TeamPlanApprovalResponseEvent,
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
/// [`LIVE_TEAM_EVENT_NAMES`]: agent_team_contracts::team::events::LIVE_TEAM_EVENT_NAMES
fn mappings() -> Vec<ErasedMapping> {
    // 会话级三类：实例级发，路由取信封外层的 leader 会话。
    let status_changed =
        EventMapping::<TeamMemberStatusChangedEvent>::envelope_typed(EventDelivery::Instance)
            .into();
    let mode_changed =
        EventMapping::<TeamMemberModeChangedEvent>::envelope_typed(EventDelivery::Instance).into();
    let terminated =
        EventMapping::<TeamMemberTerminatedEvent>::envelope_typed(EventDelivery::Instance).into();
    // 进程级两类：全局发——实例级登记会被写侧目录校验拒绝（进程级记录要求目录
    // 可见性允许无工作区的接收者），全局发是这两条在统一入口下的唯一可达形态。
    let inbox_message =
        EventMapping::<TeamInboxMessageEvent>::envelope_typed(EventDelivery::Global).into();
    let deleted = EventMapping::<TeamDeletedEvent>::envelope_typed(EventDelivery::Global).into();
    let plan_request =
        EventMapping::<TeamPlanApprovalRequestEvent>::envelope_typed(EventDelivery::Global).into();
    let plan_response =
        EventMapping::<TeamPlanApprovalResponseEvent>::envelope_typed(EventDelivery::Global).into();
    let permission_request =
        EventMapping::<TeamPermissionRequestEvent>::envelope_typed(EventDelivery::Global).into();
    let permission_response =
        EventMapping::<TeamPermissionResponseEvent>::envelope_typed(EventDelivery::Global).into();
    let permission_update =
        EventMapping::<TeamPermissionUpdateEvent>::envelope_typed(EventDelivery::Global).into();
    let mode_set_request =
        EventMapping::<TeamModeSetRequestEvent>::envelope_typed(EventDelivery::Global).into();
    vec![
        status_changed,
        mode_changed,
        terminated,
        inbox_message,
        deleted,
        plan_request,
        plan_response,
        permission_request,
        permission_response,
        permission_update,
        mode_set_request,
    ]
}

#[cfg(test)]
#[path = "../../tests/unit/plugin/public_events/tests.rs"]
mod tests;
