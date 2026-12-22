//! `team.*` 事件的声明：13 类团队事件的 Cordis 事件标记与载荷重导出。
//!
//! 本模块只声明"事件名 + 载荷类型"，**不发射**。唯一的发射出口是 `agent-coordination` 插件的
//! [`TeamEventSink`]，各层只持有它的克隆；订阅方（SSE 公开投影）用 [`cordis_rs::Event`] 的类型
//! 参数订阅，因此发射方与订阅方都不必直接读 `core-wire` 的命名空间。
//!
//! # 载荷形态：领域信封 + wire 属性
//!
//! 载荷统一是进程内事件的标准外层 [`core_domain_events::EventEnvelope`]，外层字段
//! （`uuid` / `type` / `timestamp` / `source` / `session_id`）与业务数据分开；业务数据放在
//! `properties` 里，类型直接复用 `core-wire` 已定稿的 `EventTeamXxxProperties`，因此公开投影
//! 仍是"属性体透传"，没有字段转换。
//!
//! 这与 agent-runtime、permission-approval、mcp 的口径一致：外层由发布方在发布时填
//! `uuid`/时间/来源，事件定义只决定 [`Event::NAME`] 与 `properties` 的形状。`properties` 的
//! `type` 取值与 [`Event::NAME`] 由同一张表对齐（见 [`TEAM_EVENT_NAMES`] 与 crate 的
//! `tests/team_events.rs`），字段形状以 `core-wire` 为准。
//!
//! # 本轮发射 5 类
//!
//! 有事实来源、本轮真发射的是：成员状态变化、成员模式变化、成员终止、收件箱消息、团队删除。
//! 其余 8 类**只声明**，发射点待上游能力：
//!
//! - `team.permission_request` / `team.permission_response`：审批链在 `permission-approval`
//!   插件，团队视角的派生需要旁听上游事件（TODO，本轮不做）。
//! - `team.permission_update`：规则更新事件的形状是 `allow/deny/ask_rules` 三条映射，与契约的
//!   `tool_name + rules + behavior` 不是一一对应，语义待定（TODO）。
//! - `team.mode_set_request`：契约里有 `StructuredMessage::ModeSetRequest`，但全仓没有生产者
//!   （TODO，需要一条"成员请求切换档位"的链路）。
//! - `team.plan_approval_request` / `team.plan_approval_response`：计划审批能力尚不存在（TODO）。
//! - `team.sandbox.permission.request` / `team.sandbox.permission.response`：沙箱权限拦截能力
//!   尚不存在（TODO）。
//!
//! 在发射点落地之前，这 8 类不登记进公开事件目录：目录里只出现真会到达客户端的事件类型。

use cordis_rs::Event;
use core_domain_events::EventEnvelope;

/// `core-wire` 的团队事件载荷模块。
///
/// 属性体（`Properties`）是事件业务数据；同模块里的 `EventTeamXxx` 信封与 `Type` 枚举属于**对外
/// 传输契约**（SSE 契约与客户端解码用），不再作为进程内事件的载荷。整模块重导出，调用点不必再走
/// 一层命名空间。
pub use core_wire::events::team;
pub use core_wire::events::team::*;

/// 声明一个团队事件：事件名进 [`Event::NAME`]，载荷是"领域信封 + wire 属性"。
macro_rules! team_event {
    ($(#[$meta:meta])* $name:ident => $event:literal, $properties:ty) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        pub struct $name;

        impl Event for $name {
            const NAME: &'static str = $event;
            type Args = EventEnvelope<$properties>;
            type Output = ();
        }
    };
}

team_event!(
    /// `team.member.status.changed`：成员轮次受理后发 `running`、结算回 `idle` 时发 `idle`、
    /// 收到关闭请求时发 `shutdown_requested`。
    ///
    /// 外层 `session_id` 是团队的 leader 会话（公开投影据此走会话流）；`properties` 里的
    /// `sessionID` 同步填写，供客户端按契约解码。
    TeamMemberStatusChangedEvent => "team.member.status.changed", EventTeamMemberStatusChangedProperties
);
team_event!(
    /// `team.member.mode.changed`：成员档位批量切换提交之后，每个**实际变更**的成员一条。
    ///
    /// `previous_mode` 在成员没有历史档位时缺省，`changed_by` 是发起方标识；外层同样带 leader
    /// 会话。
    TeamMemberModeChangedEvent => "team.member.mode.changed", EventTeamMemberModeChangedProperties
);
team_event!(
    /// `team.member.terminated`：成员名册收敛之后一条。
    ///
    /// `reason` 是自由字符串，本实现的取值约定是 `"terminated"`（显式强制终止）与
    /// `"disbanded"`（团队解散级联终止）；外层带 leader 会话。
    TeamMemberTerminatedEvent => "team.member.terminated", EventTeamMemberTerminatedProperties
);
team_event!(
    /// `team.inbox.message`：成员消息投递的邮箱写入确认之后一条。
    ///
    /// `properties` 没有会话标识，外层也不填 `session_id`：事件按进程级全局流发布。
    TeamInboxMessageEvent => "team.inbox.message", EventTeamInboxMessageProperties
);
team_event!(
    /// `team.deleted`：团队目录与会话指针删除之后一条。
    ///
    /// `properties` 的 `sessionID` 是可选字段，本实现保持缺省；外层同样不填 `session_id`，
    /// 事件按进程级全局流发布。
    TeamDeletedEvent => "team.deleted", EventTeamDeletedProperties
);
team_event!(
    /// `team.plan_approval_request`：成员提交计划、等待 leader 审批时应当发射。
    ///
    /// **TODO**：计划审批能力尚不存在，本轮只声明、不发射、不登记公开事件目录。
    TeamPlanApprovalRequestEvent => "team.plan_approval_request", EventTeamPlanApprovalRequestProperties
);
team_event!(
    /// `team.plan_approval_response`：leader 对成员计划给出结论时应当发射。
    ///
    /// **TODO**：计划审批能力尚不存在，本轮只声明、不发射、不登记公开事件目录。
    TeamPlanApprovalResponseEvent => "team.plan_approval_response", EventTeamPlanApprovalResponseProperties
);
team_event!(
    /// `team.sandbox.permission.request`：成员的沙箱权限请求发起时应当发射。
    ///
    /// **TODO**：沙箱权限拦截能力尚不存在，本轮只声明、不发射、不登记公开事件目录。
    TeamSandboxPermissionRequestEvent => "team.sandbox.permission.request", EventTeamSandboxPermissionRequestProperties
);
team_event!(
    /// `team.sandbox.permission.response`：沙箱权限请求得到答复时应当发射。
    ///
    /// **TODO**：沙箱权限拦截能力尚不存在，本轮只声明、不发射、不登记公开事件目录。
    TeamSandboxPermissionResponseEvent => "team.sandbox.permission.response", EventTeamSandboxPermissionResponseProperties
);
team_event!(
    /// `team.permission_request`：成员发起工具权限询问时应当发射。
    ///
    /// **TODO**：事实来源是 `permission-approval` 插件的 `permission.asked`，团队视角的派生需要
    /// 旁听上游事件，本轮不做；只声明、不发射、不登记公开事件目录。
    TeamPermissionRequestEvent => "team.permission_request", EventTeamPermissionRequestProperties
);
team_event!(
    /// `team.permission_response`：成员的权限询问得到答复时应当发射。
    ///
    /// **TODO**：事实来源是 `permission-approval` 插件的 `permission.replied`，与
    /// [`TeamPermissionRequestEvent`] 同一处缺口，本轮不做。
    TeamPermissionResponseEvent => "team.permission_response", EventTeamPermissionResponseProperties
);
team_event!(
    /// `team.permission_update`：团队的工具权限规则更新时应当发射。
    ///
    /// **TODO**：上游 `permission.rules_updated` 的形状（`allow/deny/ask` 三张表）与契约的
    /// `tool_name + rules + behavior` 不是一一对应，拆分语义待定。
    TeamPermissionUpdateEvent => "team.permission_update", EventTeamPermissionUpdateProperties
);
team_event!(
    /// `team.mode_set_request`：成员请求切换自己的权限档位时应当发射。
    ///
    /// **TODO**：契约里有 `StructuredMessage::ModeSetRequest`，但全仓没有生产者。
    TeamModeSetRequestEvent => "team.mode_set_request", EventTeamModeSetRequestProperties
);

/// 全部 13 个 `team.*` 事件名，顺序是：本轮发射的 5 类在前，待上游能力的 8 类在后。
///
/// 内容直接取自各事件类型的 [`Event::NAME`]，因此不会与声明漂移；公开投影与用例用它做镜像校验。
pub const TEAM_EVENT_NAMES: [&str; 13] = [
    TeamMemberStatusChangedEvent::NAME,
    TeamMemberModeChangedEvent::NAME,
    TeamMemberTerminatedEvent::NAME,
    TeamInboxMessageEvent::NAME,
    TeamDeletedEvent::NAME,
    TeamPlanApprovalRequestEvent::NAME,
    TeamPlanApprovalResponseEvent::NAME,
    TeamSandboxPermissionRequestEvent::NAME,
    TeamSandboxPermissionResponseEvent::NAME,
    TeamPermissionRequestEvent::NAME,
    TeamPermissionResponseEvent::NAME,
    TeamPermissionUpdateEvent::NAME,
    TeamModeSetRequestEvent::NAME,
];

/// 登记进公开事件目录的团队事件名。
///
/// 沙箱权限两类仍只声明、不登记：沙箱拦截能力尚不存在。其余 11 类都有发射出口；其中
/// 计划审批与权限询问的发射点依赖上游审批链，沙箱两类不在此列。
pub const LIVE_TEAM_EVENT_NAMES: [&str; 11] = [
    TeamMemberStatusChangedEvent::NAME,
    TeamMemberModeChangedEvent::NAME,
    TeamMemberTerminatedEvent::NAME,
    TeamInboxMessageEvent::NAME,
    TeamDeletedEvent::NAME,
    TeamPlanApprovalRequestEvent::NAME,
    TeamPlanApprovalResponseEvent::NAME,
    TeamPermissionRequestEvent::NAME,
    TeamPermissionResponseEvent::NAME,
    TeamPermissionUpdateEvent::NAME,
    TeamModeSetRequestEvent::NAME,
];
