//! 权限模块的事件：对外通知事件（按权限事件清单定义，每个事件都带微秒时间戳）和权限检查的候选事件。
use cordis_plugin_sdk::Event;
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

/// 权限检查事件的候选契约；尚未与上游事件提供方对齐，插件当前不注册此监听。
use crate::contracts::permission::{FrozenToolCall, PermissionDecision, PermissionError};

/// 本地定义的候选事件，不代表上游已经提供同名事件或相同参数。
/// TODO(权限事件接入)：上游提供真实事件后，核对类型、名称和输入输出，替换或移除此候选。
/// TODO(权限返回映射)：确认三态、业务错误与事件回调错误的承载方式及 next 续链语义。
pub struct PermissionCheck;
impl Event for PermissionCheck {
    const NAME: &'static str = "codeagent.permission.check";
    type Args = FrozenToolCall;
    type Output = Result<PermissionDecision, PermissionError>;
}
