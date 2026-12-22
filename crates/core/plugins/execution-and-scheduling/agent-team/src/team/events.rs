//! 团队事件的唯一发射出口。
//!
//! 团队事件都从这里发出：成员状态变化、成员模式变化、成员终止、收件箱
//! 消息、团队删除。协调器的各层（生命周期层、关闭协调器、团队协调器）只调用 [`TeamEventSink`] 的
//! 方法，不直接持有 `Context` 或调用 `ctx.emit`——"插件内只有一个发射模块"因此是结构性的，而不是
//! 约定。
//!
//! # 载荷：领域信封 + wire 属性
//!
//! 事件载荷是进程内事件的标准外层 [`EventEnvelope`]：`uuid` / `type` / `timestamp` / `source` /
//! `session_id` 由本模块在发布时填写，业务数据放在 `properties` 里（类型复用 `core-wire` 的
//! `EventTeamXxxProperties`）。这与 agent-runtime、permission-approval、mcp 的口径一致。
//!
//! 外层 `session_id` 是**路由事实**：带会话的三类（状态、档位、终止）填团队的 leader 会话，公开
//! 登记按它路由会话流；`team.inbox.message` 与 `team.deleted` 没有会话，外层保持缺省，按全局发
//! 进进程级全局流。信封可见性固定为 [`EventVisibility::Public`]：5 类都是对外事件，注册器形态的
//! 映射只放行公开信封。
//!
//! # 先落事实，再发事件
//!
//! 每个方法都由调用点在**状态变更已经落盘之后**调用（名册写后重读确认、邮箱写入确认、目录删除
//! 完成）。事件只是那次变更的对外投影，因此：
//!
//! - **发射失败不影响业务**：这里只记一条固定 WARN，不返回错误、不回滚调用方的状态变更；调用方
//!   拿到的仍是它自己的业务结果。
//! - **载荷字段取自调用点已有的领域数据**：本模块不读档案、不查运行时；字段由调用方给出。
//! - **事件的 `type` 与 [`Event::NAME`] 一致**：信封的 `type` 直接取事件声明的名字。
//!
//! # 作用域
//!
//! 带会话标识的三类（状态、模式、终止）用 **leader 会话**填信封的 `session_id`，`properties` 里的
//! `sessionID` 同步填写（契约要求该字段可缺省存在，客户端按它解码）。调用点拿不到 leader 会话时
//! 本出口保持静默（不发事件）：旧公开投影「丢弃而不是降级成进程事件」的语义迁到了发射点——信封
//! 路径的路由只认外层字段，缺会话的信封会被发布器按进程级事实发进全局流，守卫因此必须在这里。
//!
//! # 没有 Cordis 上下文的装配
//!
//! 单元测试的协调器装配不经过 Cordis，用 [`TeamEventSink::disabled`] 构造一个不发射的出口：它保留
//! 接口形状，让各层不必为"测试里没有 `ctx`"写另一条代码路径。
//!
//! # 尚未接入的 8 类（TODO）
//!
//! 契约 crate 还声明了 8 类本轮没有发射点的 `team.*`（`permission_request`、`permission_response`、
//! `permission_update`、`mode_set_request`、计划审批 2 类、沙箱权限 2 类）。它们在这里**没有**对应
//! 方法：方法的入参必须能由某个调用点的既有领域事实填满，凭空造一个"永远没人调用"的发射方法只会
//! 让缺口更难发现。缺口的归因与落地条件见契约 crate 的模块文档。

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use agent_team_contracts::team::MemberStatus;
use agent_team_contracts::team::events::{
    EventTeamDeletedProperties, EventTeamInboxMessageProperties,
    EventTeamMemberModeChangedProperties, EventTeamMemberStatusChangedProperties,
    EventTeamMemberStatusChangedPropertiesMemberStatus, EventTeamMemberTerminatedProperties,
    EventTeamModeSetRequestProperties, EventTeamPermissionRequestProperties,
    EventTeamPermissionResponseProperties, EventTeamPermissionUpdateProperties,
    EventTeamPlanApprovalRequestProperties, EventTeamPlanApprovalResponseProperties,
    TeamDeletedEvent, TeamInboxMessageEvent, TeamMemberModeChangedEvent,
    TeamMemberStatusChangedEvent, TeamMemberTerminatedEvent, TeamModeSetRequestEvent,
    TeamPermissionRequestEvent, TeamPermissionResponseEvent, TeamPermissionUpdateEvent,
    TeamPlanApprovalRequestEvent, TeamPlanApprovalResponseEvent,
};
use cordis_plugin_sdk::{Context, Event, PluginRunContext};
use core_domain_events::{EventEnvelope, EventVisibility};

/// 团队事件的来源标识：写进信封的 `source`，便于订阅方按插件过滤。
const SOURCE: &str = "agent-team";

/// 进程内递增的事件序号；同一毫秒内先后生成的信封靠它区分。
static EVENT_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// 进程内唯一种子：插件层不读 `std::process`，用本进程第一次生成标识时刻的纳秒低 12 位代替 pid
/// 参与 UUID 布局。
static PROCESS_SEED: OnceLock<u64> = OnceLock::new();

/// 团队事件的唯一发射出口。
///
/// 可克隆：克隆共享同一个 Cordis 上下文视图。装配在 `apply` 里构造一次，分别交给生命周期层、关闭
/// 协调器与团队协调器。
#[derive(Clone)]
pub struct TeamEventSink {
    /// 插件代次的上下文视图；`None` 表示本装配不发射事件（不经过 Cordis 的协调器装配）。
    ///
    /// `Context` 与 `PluginRunContext` 一样持有 `Arc<RuntimeInner>`；本出口又被装进本代次发布的
    /// 服务，而服务在运行时目录里，因此这里**确实**存在一条强引用环
    /// （`Context → RuntimeInner → 发布的服务 → 协调器 → 本出口`）。它不是泄漏：代次 `retire`
    /// 会从目录撤回本次发布，环随之断开；`session-management` 的事件出口也是同一形状。保存
    /// `Context` 而不是 `PluginRunContext` 只少存一层代次资源句柄，不改变这个机制。
    context: Option<Context>,
}

impl TeamEventSink {
    /// 用插件装配期取得的运行上下文构造发射出口。
    ///
    /// 只保留上下文视图（不保留插件代次的资源句柄）：事件派发只需要运行时目录与监听器，不需要
    /// 代次资源所有权。与发布服务之间的强引用环由代次 `retire` 撤回发布时断开（见
    /// [`TeamEventSink`] 的字段说明）。
    pub fn new(context: &PluginRunContext) -> Self {
        Self {
            context: Some(context.context().clone()),
        }
    }

    /// 构造一个不发射任何事件的出口，供不经过 Cordis 的协调器装配使用。
    ///
    /// 它保留与 [`TeamEventSink::new`] 完全相同的接口：各层不需要为"没有宿主上下文"分支，
    /// 也不会因此改变业务流程。
    pub fn disabled() -> Self {
        Self { context: None }
    }

    /// 成员状态变化：轮次受理后发 `running`、结算回空闲后发 `idle`、收到关闭请求后发
    /// `shutdown_requested`。
    ///
    /// `member_agent_id` 是成员的代理标识（同时也是它的会话标识）；`session_id` 是团队的 leader
    /// 会话，既是信封的路由事实，也写进 `properties.sessionID`。两者都可以缺省：缺省会话时本
    /// 方法保持静默（见模块文档的作用域说明）。
    pub fn member_status_changed(
        &self,
        team_name: &str,
        member_name: &str,
        member_agent_id: Option<&str>,
        session_id: Option<&str>,
        status: MemberStatus,
    ) {
        // 无路由会话的会话级事件没有接收者：保持旧公开投影「丢弃而不是降级成进程事件」
        // 的语义。信封路径的路由只认外层字段，缺会话的信封会被发布器按进程级事实发进
        // 全局流，因此守卫留在发射点（与 permission 插件进程级实例的静默口径一致）。
        let Some(session_id) = session_id else {
            return;
        };
        self.emit::<TeamMemberStatusChangedEvent>(envelope(
            TeamMemberStatusChangedEvent::NAME,
            Some(session_id),
            member_status_changed_properties(
                team_name,
                member_name,
                member_agent_id,
                Some(session_id),
                status,
            ),
        ));
    }

    /// 成员结算回空闲后派发 `TeammateIdle` Hook；失败只记固定 WARN。
    pub async fn teammate_idle(
        &self,
        team_name: &str,
        member_name: &str,
        member_agent_id: Option<&str>,
        session_id: Option<&str>,
    ) {
        let Some(context) = &self.context else {
            return;
        };
        let request = hook_management_contracts::ExecuteCodeAgentHookRequest {
            invocation_id: None,
            recheck: None,
            hook_name: "TeammateIdle".into(),
            cwd: std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("/")),
            session_id: session_id.unwrap_or_default().to_owned(),
            input: serde_json::json!({
                "team_name": team_name,
                "member_name": member_name,
                "agent_id": member_agent_id,
                "agent_type": "teammate",
            }),
            managed: false,
            decision_only: false,
            budget: Duration::from_secs(10),
            non_interactive: true,
        };
        if context
            .notify_serial::<hook_management_contracts::services::TeammateIdleHook>(
                cordis_plugin_sdk::EventRouting::GlobalOnly,
                request,
            )
            .await
            .is_err()
        {
            agent_telemetry::event!(Warn, "a teammate idle hook could not be dispatched");
            tracing::warn!(
                target: crate::LOG_TARGET,
                event = hook_management_contracts::services::TeammateIdleHook::NAME,
                "error.type" = "dispatch_failed",
                "a teammate idle hook could not be dispatched"
            );
        }
    }

    /// 成员模式变化：`set_member_modes` 提交之后，每个实际变更的成员一条。
    ///
    /// `previous_mode` 是变更前的档位（成员没有历史档位时缺省）；`current_mode` 是提交后的档位；
    /// `changed_by` 是变更发起方标识。缺省会话时与状态变化一样保持静默。
    pub fn member_mode_changed(
        &self,
        team_name: &str,
        member_name: &str,
        member_agent_id: Option<&str>,
        session_id: Option<&str>,
        previous_mode: Option<&str>,
        current_mode: &str,
        changed_by: &str,
    ) {
        let Some(session_id) = session_id else {
            return;
        };
        self.emit::<TeamMemberModeChangedEvent>(envelope(
            TeamMemberModeChangedEvent::NAME,
            Some(session_id),
            member_mode_changed_properties(
                team_name,
                member_name,
                member_agent_id,
                Some(session_id),
                previous_mode,
                current_mode,
                changed_by,
            ),
        ));
    }

    /// 成员终止：名册收敛之后一条。
    ///
    /// `reason` 是自由字符串的实现约定：显式强制终止与被团队解散分开取值
    /// （[`TERMINATED_REASON`] / [`DISBANDED_REASON`]）。缺省会话时与状态变化一样保持静默。
    pub fn member_terminated(
        &self,
        team_name: &str,
        member_name: &str,
        session_id: Option<&str>,
        reason: &str,
    ) {
        let Some(session_id) = session_id else {
            return;
        };
        self.emit::<TeamMemberTerminatedEvent>(envelope(
            TeamMemberTerminatedEvent::NAME,
            Some(session_id),
            member_terminated_properties(team_name, member_name, Some(session_id), reason),
        ));
    }

    /// 成员提交计划、等待 leader 审批：一条全局事件。
    pub fn plan_approval_request(
        &self,
        team_name: &str,
        from: &str,
        request_id: &str,
        plan_content: &str,
    ) {
        self.emit::<TeamPlanApprovalRequestEvent>(envelope(
            TeamPlanApprovalRequestEvent::NAME,
            None,
            EventTeamPlanApprovalRequestProperties {
                team_name: team_name.to_owned(),
                from: from.to_owned(),
                request_id: request_id.to_owned(),
                plan_content: plan_content.to_owned(),
            },
        ));
    }

    /// leader 对计划给出结论：一条全局事件。
    pub fn plan_approval_response(
        &self,
        team_name: &str,
        from: &str,
        request_id: &str,
        approved: bool,
    ) {
        self.emit::<TeamPlanApprovalResponseEvent>(envelope(
            TeamPlanApprovalResponseEvent::NAME,
            None,
            EventTeamPlanApprovalResponseProperties {
                team_name: team_name.to_owned(),
                from: from.to_owned(),
                request_id: request_id.to_owned(),
                approved,
            },
        ));
    }

    /// 成员发起工具权限询问：一条全局事件。
    #[allow(clippy::too_many_arguments)]
    pub fn permission_request(
        &self,
        team_name: &str,
        agent_id: &str,
        request_id: &str,
        tool_name: &str,
        tool_use_id: &str,
        worker_name: Option<&str>,
        worker_color: Option<&str>,
        input: Option<BTreeMap<String, serde_json::Value>>,
    ) {
        self.emit::<TeamPermissionRequestEvent>(envelope(
            TeamPermissionRequestEvent::NAME,
            None,
            EventTeamPermissionRequestProperties {
                team_name: team_name.to_owned(),
                agent_id: agent_id.to_owned(),
                request_id: request_id.to_owned(),
                tool_name: tool_name.to_owned(),
                tool_use_id: tool_use_id.to_owned(),
                worker_name: worker_name.map(str::to_owned),
                worker_color: worker_color.map(str::to_owned),
                description: None,
                input,
            },
        ));
    }

    /// 成员权限询问得到答复：一条全局事件。
    pub fn permission_response(
        &self,
        team_name: &str,
        agent_id: &str,
        request_id: &str,
        decision: &str,
    ) {
        self.emit::<TeamPermissionResponseEvent>(envelope(
            TeamPermissionResponseEvent::NAME,
            None,
            EventTeamPermissionResponseProperties {
                team_name: team_name.to_owned(),
                agent_id: agent_id.to_owned(),
                request_id: request_id.to_owned(),
                decision: decision.to_owned(),
            },
        ));
    }

    /// 团队权限规则更新：一条全局事件。
    pub fn permission_update(
        &self,
        team_name: &str,
        tool_name: &str,
        rules: BTreeMap<String, serde_json::Value>,
        behavior: &str,
    ) {
        self.emit::<TeamPermissionUpdateEvent>(envelope(
            TeamPermissionUpdateEvent::NAME,
            None,
            EventTeamPermissionUpdateProperties {
                team_name: team_name.to_owned(),
                tool_name: tool_name.to_owned(),
                rules,
                behavior: behavior.to_owned(),
            },
        ));
    }

    /// 请求把成员切到指定权限档位：一条全局事件。
    pub fn mode_set_request(&self, team_name: &str, mode: &str) {
        self.emit::<TeamModeSetRequestEvent>(envelope(
            TeamModeSetRequestEvent::NAME,
            None,
            EventTeamModeSetRequestProperties {
                team_name: team_name.to_owned(),
                mode: mode.to_owned(),
            },
        ));
    }

    /// 团队删除：团队目录与会话指针删除之后一条。
    ///
    /// 载荷的 `sessionID` 是**可选**字段（DTO 带 `Option<String>`），删除之后不再依赖 leader 会话，
    /// 因此这里保持缺省，信封也不带会话：事件按进程级全局流映射。
    pub fn team_deleted(&self, team_name: Option<&str>) {
        self.emit::<TeamDeletedEvent>(envelope(
            TeamDeletedEvent::NAME,
            None,
            team_deleted_properties(team_name),
        ));
    }

    /// 收件箱消息：`send_message` 的邮箱写入确认之后一条。
    ///
    /// 载荷没有会话标识（全局作用域）；`timestamp` 由调用点取写信时刻的 RFC 3339 字符串。
    pub fn inbox_message(
        &self,
        team_name: &str,
        recipient_name: &str,
        sender_name: &str,
        message_text: &str,
        timestamp: &str,
    ) {
        self.emit::<TeamInboxMessageEvent>(envelope(
            TeamInboxMessageEvent::NAME,
            None,
            inbox_message_properties(
                team_name,
                recipient_name,
                sender_name,
                message_text,
                timestamp,
            ),
        ));
    }

    /// 发一个事件；失败只记一条固定 WARN。
    ///
    /// 事件是通知，不是业务动作：监听方失败不能让一次已经落盘的写入被回滚，因此这里吞掉错误。
    /// 诊断只带事件名与失败类别，不带载荷内容（载荷里有团队名、成员名与消息正文）。
    fn emit<E: Event<Output = ()>>(&self, payload: E::Args) {
        let Some(context) = &self.context else {
            return;
        };
        if context.emit::<E>(payload).is_err() {
            agent_telemetry::event!(Warn, "a team event could not be emitted");
            tracing::warn!(
                target: crate::LOG_TARGET,
                event = E::NAME,
                "error.type" = "dispatch_failed",
                "a team event could not be emitted"
            );
        }
    }
}

/// 显式强制终止的退出原因：与团队解散分开取值，界面据此区分"被终止"与"团队没了"。
pub const TERMINATED_REASON: &str = "terminated";
/// 成员接受关闭并完成收尾后的退出原因。
pub const NORMAL_EXIT_REASON: &str = "normal_exit";
/// 团队解散时成员的退出原因。
pub const DISBANDED_REASON: &str = "disbanded";

/// 给业务属性套上进程内事件的标准外层：标识按时间有序、时间精确到毫秒、来源固定。
///
/// 可见性固定为公开（5 类 `team.*` 都是对外事件，取值由事件类型决定）；`session_id`
/// 是路由事实，为 `None` 时外层不填该字段（事件因此进入进程级全局流）。
fn envelope<P>(
    event_type: &'static str,
    session_id: Option<&str>,
    properties: P,
) -> EventEnvelope<P> {
    let envelope = EventEnvelope::new(now_event_id(), event_type, now_rfc3339(), properties)
        .with_visibility(EventVisibility::Public)
        .with_source(SOURCE);
    match session_id {
        Some(session) => envelope.with_session_id(session),
        None => envelope,
    }
}

/// 生成按时间有序的事件标识，写成 UUID 的 36 位字符串格式。
///
/// 布局与 UUIDv7 一致：前 48 位是 Unix 纪元起的毫秒数，随后是版本号 7、12 位进程种子、变体标记
/// 10，其余 62 位是进程内递增序号。标识不依赖随机数，因此只保证同一台机器上不重复；同一进程里
/// 先后生成的标识按生成顺序递增。
fn now_event_id() -> String {
    let ms = unix_ms_now();
    let seed = *PROCESS_SEED.get_or_init(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|passed| u64::try_from(passed.subsec_nanos()).unwrap_or(0) & 0x0FFF)
            .unwrap_or(0)
    });
    let sequence = EVENT_SEQUENCE.fetch_add(1, Ordering::Relaxed) & ((1u64 << 62) - 1);
    let high = (u64::try_from(ms).unwrap_or(u64::MAX) << 16) | (0x7 << 12) | seed;
    let low = (0b10u64 << 62) | sequence;
    format!(
        "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
        high >> 32,
        (high >> 16) & 0xFFFF,
        high & 0xFFFF,
        low >> 48,
        low & 0xFFFF_FFFF_FFFF
    )
}

/// 当前时间：RFC 3339 格式的 UTC 时间，精确到毫秒。
fn now_rfc3339() -> String {
    format_rfc3339_ms(unix_ms_now())
}

/// 当前时间与 Unix 纪元的毫秒差。
fn unix_ms_now() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|passed| passed.as_millis())
        .unwrap_or(0)
}

/// 把 Unix 毫秒格式化成 RFC 3339（UTC，毫秒精度）。
fn format_rfc3339_ms(unix_ms: u128) -> String {
    const DAY_MS: u128 = 86_400_000;
    let days = unix_ms / DAY_MS;
    let day_ms = unix_ms % DAY_MS;
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + u128::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        day_ms / 3_600_000,
        day_ms / 60_000 % 60,
        day_ms / 1_000 % 60,
        day_ms % 1_000
    )
}

/// 成员状态变化的属性体：信封的 `properties`。
pub(crate) fn member_status_changed_properties(
    team_name: &str,
    member_name: &str,
    member_agent_id: Option<&str>,
    session_id: Option<&str>,
    status: MemberStatus,
) -> EventTeamMemberStatusChangedProperties {
    let member_status = match status {
        MemberStatus::Running => EventTeamMemberStatusChangedPropertiesMemberStatus::Running,
        MemberStatus::Idle => EventTeamMemberStatusChangedPropertiesMemberStatus::Idle,
        MemberStatus::ShutdownRequested => {
            EventTeamMemberStatusChangedPropertiesMemberStatus::ShutdownRequested
        }
    };
    EventTeamMemberStatusChangedProperties {
        session_id: session_id.map(str::to_owned),
        team_name: team_name.to_owned(),
        member_name: member_name.to_owned(),
        member_status,
        member_agent_id: member_agent_id.map(str::to_owned),
    }
}

/// 成员模式变化的属性体。
#[allow(clippy::too_many_arguments)] // 载荷就是 7 个字段；拆成结构体只会把同一个形状写两遍。
pub(crate) fn member_mode_changed_properties(
    team_name: &str,
    member_name: &str,
    member_agent_id: Option<&str>,
    session_id: Option<&str>,
    previous_mode: Option<&str>,
    current_mode: &str,
    changed_by: &str,
) -> EventTeamMemberModeChangedProperties {
    EventTeamMemberModeChangedProperties {
        session_id: session_id.map(str::to_owned),
        team_name: team_name.to_owned(),
        member_name: member_name.to_owned(),
        member_agent_id: member_agent_id.map(str::to_owned),
        previous_mode: previous_mode.map(str::to_owned),
        current_mode: current_mode.to_owned(),
        changed_by: changed_by.to_owned(),
    }
}

/// 成员终止的属性体。
pub(crate) fn member_terminated_properties(
    team_name: &str,
    member_name: &str,
    session_id: Option<&str>,
    reason: &str,
) -> EventTeamMemberTerminatedProperties {
    EventTeamMemberTerminatedProperties {
        session_id: session_id.map(str::to_owned),
        team_name: team_name.to_owned(),
        member_name: member_name.to_owned(),
        reason: reason.to_owned(),
    }
}

/// 团队删除的属性体。
pub(crate) fn team_deleted_properties(team_name: Option<&str>) -> EventTeamDeletedProperties {
    EventTeamDeletedProperties {
        session_id: None,
        team_name: team_name.map(str::to_owned),
    }
}

/// 收件箱消息的属性体。
pub(crate) fn inbox_message_properties(
    team_name: &str,
    recipient_name: &str,
    sender_name: &str,
    message_text: &str,
    timestamp: &str,
) -> EventTeamInboxMessageProperties {
    EventTeamInboxMessageProperties {
        team_name: team_name.to_owned(),
        recipient_name: recipient_name.to_owned(),
        sender_name: sender_name.to_owned(),
        message_text: message_text.to_owned(),
        timestamp: timestamp.to_owned(),
    }
}

#[cfg(test)]
#[path = "../../tests/unit/team/events/tests.rs"]
mod tests;
