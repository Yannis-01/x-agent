//! 权限模块的对外通知事件：按权限事件清单定义，每个事件都带微秒时间戳。
//!
//! 事件定义放在共享契约里，权限、审批和 Agent Runtime 都按同一个 Rust 类型监听；
//! Cordis 以 `(TypeId, NAME)` 识别事件，监听方必须复用这里的类型，不能各自定义同名事件。
use cordis_plugin_sdk::Event;
use core_contracts::InheritanceTree;
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;

/// 事件时间戳：从 Unix 纪元（1970-01-01T00:00:00Z）起经过的微秒数。
pub type EventTimestamp = u64;

/// `permission.asked` 的内容：权限请求已发出，等待用户回复。
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionAskedProperties {
    /// 事件时间戳，微秒。
    pub timestamp: EventTimestamp,
    /// 权限请求 ID。
    pub id: String,
    /// 会话 ID。
    #[serde(rename = "sessionID")]
    pub session_id: String,
    /// 权限目标名称，通常是工具名。
    pub permission: String,
    /// 权限模式列表，可能为空。
    pub patterns: Vec<String>,
    /// “始终允许”的可选项，供客户端判断是否展示该选项。
    #[serde(rename = "permissionSuggestions")]
    pub permission_suggestions: Vec<Value>,
    /// 权限元数据：工具相关的字段，例如命令、文件路径。
    pub metadata: Value,
    /// 始终允许的规则列表，可能为空。
    pub always: Vec<String>,
    /// 工具定位信息，存在时包含 messageID 和 callID。
    pub tool: Option<Value>,
    /// Agent 标识，子代理或团队成员发起的请求才有，格式 `workerName@teamName`。
    #[serde(rename = "agent_id", skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    /// Agent 显示名。
    #[serde(rename = "agent_name", skip_serializing_if = "Option::is_none")]
    pub agent_name: Option<String>,
    /// Agent 显示颜色。
    #[serde(rename = "agent_color", skip_serializing_if = "Option::is_none")]
    pub agent_color: Option<String>,
    /// 发起询问的代理继承树；子代理发起的请求才有。
    ///
    /// 这是进程内事件的路由事实：SSE 转换层按根节点确定对外事件的会话。它不进入对外载荷，
    /// 客户端只从 `sessionID` 读取最终路由。
    #[serde(skip_serializing)]
    pub inheritance_tree: Option<InheritanceTree>,
}

/// `permission.replied` 的内容：权限请求已回复。
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionRepliedProperties {
    /// 事件时间戳，微秒。
    pub timestamp: EventTimestamp,
    /// 会话 ID。
    #[serde(rename = "sessionID")]
    pub session_id: String,
    /// 权限请求 ID。
    #[serde(rename = "requestID")]
    pub request_id: String,
    /// 用户回复类型：once、always 或 reject。
    pub reply: String,
    /// 实际生效的回复：always 被降级时为 once。
    pub effective_reply: String,
}

/// `permission.mode_changed` 的内容：会话的权限模式已切换。
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionModeChangedProperties {
    /// 事件时间戳，微秒。
    pub timestamp: EventTimestamp,
    /// 会话 ID。
    #[serde(rename = "sessionID")]
    pub session_id: String,
    /// 切换后的权限模式。
    pub mode: String,
    /// 模式是否可用。
    pub available: bool,
    /// 模式不可用的原因。
    pub unavailable_reason: Option<String>,
}

/// `permission.rules_updated` 的内容：权限规则已更新；规则按来源分组。
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionRulesUpdatedProperties {
    /// 事件时间戳，微秒。
    pub timestamp: EventTimestamp,
    /// 规则所属的会话 ID；工作区级的规则没有会话，此时不带这个字段。
    #[serde(rename = "sessionID", skip_serializing_if = "String::is_empty")]
    pub session_id: String,
    /// 按来源分组的允许规则。
    pub allow_rules: BTreeMap<String, Vec<String>>,
    /// 按来源分组的拒绝规则。
    pub deny_rules: BTreeMap<String, Vec<String>>,
    /// 按来源分组的询问规则。
    pub ask_rules: BTreeMap<String, Vec<String>>,
}

/// `permission.timeout` 的内容：权限请求等待回复超时。
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionTimeoutProperties {
    /// 事件时间戳，微秒。
    pub timestamp: EventTimestamp,
    /// 会话 ID。
    #[serde(rename = "sessionID")]
    pub session_id: String,
    /// 超时的权限请求 ID。
    #[serde(rename = "requestID")]
    pub request_id: String,
    /// 超时原因。
    pub reason: String,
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
#[serde(rename_all = "camelCase")]
pub struct WorkingDirectoriesUpdatedProperties {
    /// 事件时间戳，微秒。
    pub timestamp: EventTimestamp,
    /// 发生变化的会话 ID。
    #[serde(rename = "sessionID")]
    pub session_id: String,
    /// 更新后的完整额外工作目录列表，不是增量。
    pub directories: Vec<WorkingDirectoryEntry>,
    /// 这次变更是否写入了配置文件。
    pub persist: bool,
}
/// 权限请求已发出。
pub struct PermissionAsked;
impl Event for PermissionAsked {
    const NAME: &'static str = "permission.asked";
    type Args = PermissionAskedProperties;
    type Output = ();
}

/// 权限请求已回复。
pub struct PermissionReplied;
impl Event for PermissionReplied {
    const NAME: &'static str = "permission.replied";
    type Args = PermissionRepliedProperties;
    type Output = ();
}

/// 会话的权限模式已切换。
pub struct PermissionModeChanged;
impl Event for PermissionModeChanged {
    const NAME: &'static str = "permission.mode_changed";
    type Args = PermissionModeChangedProperties;
    type Output = ();
}

/// 权限规则已更新。
pub struct PermissionRulesUpdated;
impl Event for PermissionRulesUpdated {
    const NAME: &'static str = "permission.rules_updated";
    type Args = PermissionRulesUpdatedProperties;
    type Output = ();
}
/// 会话的额外工作目录已变化。
pub struct WorkingDirectoriesUpdated;
impl Event for WorkingDirectoriesUpdated {
    const NAME: &'static str = "working_directories.updated";
    type Args = WorkingDirectoriesUpdatedProperties;
    type Output = ();
}

/// 权限请求等待回复超时。
pub struct PermissionTimeout;
impl Event for PermissionTimeout {
    const NAME: &'static str = "permission.timeout";
    type Args = PermissionTimeoutProperties;
    type Output = ();
}

/// 取得当前时间戳：从 Unix 纪元起的微秒数；系统时间早于纪元时为 0。
pub fn event_timestamp() -> EventTimestamp {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|passed| u64::try_from(passed.as_micros()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}
