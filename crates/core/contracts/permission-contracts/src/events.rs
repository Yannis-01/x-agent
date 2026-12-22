//! 权限与审批插件的进程内通知事件。
//!
//! 每个事件都用统一外层 [`EventEnvelope`] 包装：业务字段放在属性里并使用下划线命名，会话归属写在
//! 外层的 `session_id` 上。对外 SDK 事件的字段由输出适配器从这些属性转换得到，发布方和订阅方都
//! 不使用对外格式。事件类型集中定义在这里：Cordis 按类型标识和事件名识别事件，监听方必须复用
//! 这里的类型，不能各自定义同名事件。
use cordis_plugin_sdk::Event;
use core_contracts::AgentIdentity;
pub use core_domain_events::{EventEnvelope, EventVisibility};
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;

/// 权限通知事件附带扩展数据时使用的容器：键是扩展名，值不做约定。
///
/// 发布方不解释也不修改其中的内容，只负责原样传输；内容由其他插件通过
/// [`super::PermissionRequestWillAsk`] waterfall 放入。
pub type EventExtras = BTreeMap<String, Value>;

/// `permission-approval/request.asked` 的属性：一条审批请求已创建，等待用户回复。
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PermissionRequestAskedProperties {
    /// 审批请求 ID。
    pub request_id: String,
    /// 工具名；请求没有提供工具名时为请求的关联类别。
    pub tool: String,
    /// 工具的有效入参。
    pub input: serde_json::Map<String, Value>,
    /// 其他插件补充的扩展数据，随事件原样传输。
    #[serde(default, skip_serializing_if = "EventExtras::is_empty")]
    pub extras: EventExtras,
    /// 导致询问的匹配模式，可以为空。
    pub patterns: Vec<String>,
    /// 选择“始终允许”时会写入的规则，可以为空。
    pub always: Vec<String>,
    /// 工具调用 ID。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub call_id: Option<String>,
    /// 工具调用所属的消息 ID。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    /// 发起询问的代理身份；子代理发起的请求才有。
    ///
    /// 这是进程内事件的路由事实：发布方在构造信封时按身份里的主会话确定对外路由的会话。它不进入对外载荷，
    /// 客户端只从 `sessionID` 读取最终路由。
    #[serde(skip_serializing)]
    pub identity: Option<AgentIdentity>,
    /// 这次询问是否命中危险操作规则；只有 Bash 和 PowerShell 的询问才设置。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_danger: Option<bool>,
}

/// `permission-approval/request.timed_out` 的属性：请求等待回复已到期。
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PermissionRequestTimedOutProperties {
    /// 到期的请求 ID。
    pub request_id: String,
    /// 到期原因。
    pub reason: String,
    /// 创建请求时其他插件补充的扩展数据，随事件原样传输。
    #[serde(default, skip_serializing_if = "EventExtras::is_empty")]
    pub extras: EventExtras,
    /// 发起询问的代理身份；子代理发起的请求才有。
    ///
    /// 这是进程内事件的路由事实，不进入对外载荷。
    #[serde(skip_serializing)]
    pub identity: Option<AgentIdentity>,
}

/// 审批请求的终态。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionRequestOutcome {
    /// 用户批准。
    Approved,
    /// 用户拒绝。
    Rejected,
    /// 等待回复到期。
    Expired,
    /// 被发起方或所属范围取消。
    Cancelled,
}

/// 用户对审批请求的回复。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionReply {
    /// 批准这一次。
    Once,
    /// 批准这一次，并要求写入长期授权。
    Always,
    /// 拒绝。
    Reject,
}

/// `permission-approval/request.resolved` 的属性：请求到达终态。每个请求只发一次。
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PermissionRequestResolvedProperties {
    /// 请求 ID。
    pub request_id: String,
    /// 终态。
    pub outcome: PermissionRequestOutcome,
    /// 用户的回复；到期和取消时没有用户回复，不输出。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply: Option<PermissionReply>,
    /// 创建请求时其他插件补充的扩展数据，随事件原样传输。
    #[serde(default, skip_serializing_if = "EventExtras::is_empty")]
    pub extras: EventExtras,
    /// 审批记录的版本号。
    pub revision: u64,
    /// 发起询问的代理身份；子代理发起的请求才有。
    ///
    /// 这是进程内事件的路由事实，不进入对外载荷。
    #[serde(skip_serializing)]
    pub identity: Option<AgentIdentity>,
}

/// 长期授权的处理结果。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionEffectOutcome {
    /// 长期授权已写入并确认生效。
    Applied,
    /// 确认没有写入。
    NotApplied,
    /// 本地处理已结束，但无法确定是否写入。
    OutcomeUnknown,
}

/// `permission-approval/request.effect_resolved` 的属性：用户选择“始终允许”后，长期授权有了结果。
/// 只在用户选择“始终允许”时发出，每个请求最多一次。
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PermissionRequestEffectResolvedProperties {
    /// 请求 ID。
    pub request_id: String,
    /// 长期授权的处理结果。
    pub outcome: PermissionEffectOutcome,
    /// 实际生效的回复；结果未知时没有生效的回复，不输出。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effective_reply: Option<PermissionReply>,
    /// 创建请求时其他插件补充的扩展数据，随事件原样传输。
    #[serde(default, skip_serializing_if = "EventExtras::is_empty")]
    pub extras: EventExtras,
    /// 没有写入或结果未知的原因。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// 审批记录的版本号。
    pub revision: u64,
    /// 发起询问的代理身份；子代理发起的请求才有。
    ///
    /// 这是进程内事件的路由事实，不进入对外载荷。
    #[serde(skip_serializing)]
    pub identity: Option<AgentIdentity>,
}

/// 子代理事件的最终路由会话：身份里的主会话；没有身份时返回 `None`，调用方保持原会话。
pub fn permission_routing_session_id(identity: Option<&AgentIdentity>) -> Option<&str> {
    identity.map(|identity| identity.main_session_id.as_str())
}

/// `permission/session.mode_changed` 的属性：会话的权限模式已切换。
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PermissionSessionModeChangedProperties {
    /// 切换后的模式。
    pub mode: String,
    /// 会话权限记录的版本号。
    pub revision: u64,
}

/// `permission/rules.updated` 的属性：某个作用域的规则集已变更，给出变更后的完整规则。
/// 规则按来源分组，键是规则来源，值是规则字符串数组。
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PermissionRulesUpdatedProperties {
    /// 允许规则。
    pub allow_rules: BTreeMap<String, Vec<String>>,
    /// 拒绝规则。
    pub deny_rules: BTreeMap<String, Vec<String>>,
    /// 询问规则。
    pub ask_rules: BTreeMap<String, Vec<String>>,
    /// 规则集的版本号。
    pub revision: u64,
}

/// `working_directories.updated` 中的一个目录：路径和来源。
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkingDirectoryEntry {
    /// 目录的绝对路径。
    pub path: String,
    /// 目录的来源：`session`、`userSettings`、`projectSettings` 或 `localSettings` 等。
    pub source: String,
}

/// `working_directories.updated` 的内容：会话的额外工作目录已变化，给出更新后的完整列表。
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct WorkingDirectoriesUpdatedProperties {
    /// 更新后的完整额外工作目录列表，不是增量。
    pub directories: Vec<WorkingDirectoryEntry>,
    /// 这次变更是否写入了配置文件。
    pub persist: bool,
}

/// 带统一外层的对外权限事件：类型自带可见性和来源，发布方不能修改。
///
/// 标识和时间由发布方生成后交给 [`Self::envelope`]；契约里不生成标识，也不读取进程信息。
pub trait PublicEvent: Event<Output = ()> {
    /// 事件的业务属性。
    type Properties;

    /// 发布事件的插件，写在外层的来源上。
    const SOURCE: &'static str;

    /// 这个事件属于哪一层，由事件定义决定。
    const VISIBILITY: EventVisibility = EventVisibility::Public;

    /// 用给定的标识和时间生成带统一外层的事件。会话和目录至少提供一个。
    fn envelope(
        event_id: String,
        timestamp: String,
        session_id: Option<&str>,
        workspace: Option<&str>,
        properties: Self::Properties,
    ) -> EventEnvelope<Self::Properties>;
}

/// 定义一个对外通知事件：监听器只读取事实，返回值被忽略，属性带统一的外层。
macro_rules! public_notification {
    ($(#[$meta:meta])* $name:ident => $event:literal, $args:ty, $source:literal) => {
        $(#[$meta])*
        pub struct $name;

        impl Event for $name {
            const NAME: &'static str = $event;
            type Args = EventEnvelope<$args>;
            type Output = ();
        }

        impl PublicEvent for $name {
            type Properties = $args;
            const SOURCE: &'static str = $source;

            fn envelope(
                event_id: String,
                timestamp: String,
                session_id: Option<&str>,
                workspace: Option<&str>,
                properties: Self::Properties,
            ) -> EventEnvelope<Self::Properties> {
                envelope(
                    $event,
                    Self::SOURCE,
                    event_id,
                    timestamp,
                    session_id,
                    workspace,
                    properties,
                )
            }
        }
    };
}

public_notification!(
    /// 一条审批请求已创建，等待用户回复。
    PermissionRequestAsked => "permission-approval/request.asked",
    PermissionRequestAskedProperties,
    "permission-approval"
);

public_notification!(
    /// 审批请求等待回复已到期。
    PermissionRequestTimedOut => "permission-approval/request.timed_out",
    PermissionRequestTimedOutProperties,
    "permission-approval"
);

public_notification!(
    /// 审批请求到达终态。
    PermissionRequestResolved => "permission-approval/request.resolved",
    PermissionRequestResolvedProperties,
    "permission-approval"
);

public_notification!(
    /// 用户选择“始终允许”后，长期授权有了结果。
    PermissionRequestEffectResolved => "permission-approval/request.effect_resolved",
    PermissionRequestEffectResolvedProperties,
    "permission-approval"
);

public_notification!(
    /// 会话的权限模式已切换。
    PermissionSessionModeChanged => "permission/session.mode_changed",
    PermissionSessionModeChangedProperties,
    "permission"
);

public_notification!(
    /// 某个作用域的规则集已变更。
    PermissionRulesUpdated => "permission/rules.updated",
    PermissionRulesUpdatedProperties,
    "permission"
);

public_notification!(
    /// 会话的额外工作目录已变化。
    WorkingDirectoriesUpdated => "working_directories.updated",
    WorkingDirectoriesUpdatedProperties,
    "permission"
);

/// 为一条属性组装带统一外层的事件：可见性为对外，归属会话的事件不写目录。
fn envelope<P>(
    event_type: &str,
    source: &str,
    event_id: String,
    timestamp: String,
    session_id: Option<&str>,
    workspace: Option<&str>,
    properties: P,
) -> EventEnvelope<P> {
    let envelope = EventEnvelope::new(event_id, event_type, timestamp, properties)
        .with_visibility(EventVisibility::Public)
        .with_source(source);
    let session_id = session_id.filter(|id| !id.is_empty());
    let workspace = workspace.filter(|id| !id.is_empty());
    let envelope = match session_id {
        Some(session_id) => envelope.with_session_id(session_id),
        None => envelope,
    };
    match (session_id.is_some(), workspace) {
        // 归属会话的事件不写目录，目录由宿主按会话确定。
        (true, _) | (false, None) => envelope,
        (false, Some(workspace)) => envelope.with_workspace(workspace),
    }
}
