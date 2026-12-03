//! 公开协议的客户端响应模型和 Problem Details。

use core_contracts::ModelRef;
use core_contracts::{
    Durability, EventCursor, IdempotencyKey, RequestId, SessionId, ValidationError,
};
use serde::{Deserialize, Serialize, Serializer};
use serde_json::Value;

mod event_delivery;
mod problem;
pub use event_delivery::{EventDeliveryObservation, EventDeliveryTransportObservation};
pub use problem::ProblemDetails;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Capabilities {
    pub protocol_version: String,
    pub transports: Vec<String>,
    pub features: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ServiceStatus {
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_fault: Option<RuntimeStorageFault>,
    pub active_sessions: usize,
    /// 最近验证的全量备份完成时间，未验证到有效备份时为空。
    pub last_successful_full_backup_unix_seconds: Option<u64>,
    /// 当前凭据可请求服务停止。旧服务省略该字段时按无权限处理。
    #[serde(default)]
    pub can_stop: bool,
    /// 当前短期设备凭据能否主动注销。服务未公布支持时省略。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub can_logout: Option<bool>,
    /// 当前凭据可在正常服务上启动手动全量备份。
    #[serde(default)]
    pub can_create_backup: bool,
    /// 当前自动全量备份及 WAL 的正常保留天数，无调度器时为空。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_retention_days: Option<u32>,
    /// 最近一次已持久化的备份回退耗时。健康启动不改写历史。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_backup_recovery: Option<BackupRecoveryTiming>,
    /// 最近一次提交系统桌面的结果。服务未启用系统投递或尚无记录时为空。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desktop_notification_delivery: Option<DesktopNotificationDelivery>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observations: Option<RuntimeObservations>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeStorageFault {
    Corrupt,
    DiskFull,
    CriticalSchemaMissing,
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct BackupRecoveryTiming {
    pub duration_millis: u64,
    pub completed_at_unix_seconds: u64,
    pub reached: BackupRecoveryReadiness,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BackupRecoveryReadiness {
    ReadOnlyMaintenance,
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RuntimeObservations {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_bus: Option<core_contracts::sse_event::SseEventBusObservation>,
    pub cordis: CordisObservation,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity: Option<ActivityObservation>,
    /// 按传输方式统计的服务端持久事实投递积压。旧服务可省略。
    #[serde(
        default,
        deserialize_with = "event_delivery::deserialize_optional",
        skip_serializing_if = "Option::is_none"
    )]
    pub event_delivery: Option<EventDeliveryObservation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sqlite: Option<SqliteObservation>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CordisObservation {
    pub active_fibers: u64,
    pub pending_fibers: u64,
    pub transitioning_fibers: u64,
    pub unavailable_fibers: u64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ActivityObservation {
    pub active_turns: u64,
    pub queued_turns: u64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SqliteObservation {
    /// SQLite 逻辑数据库页容量，包括可复用页。
    pub allocated_bytes: u64,
    pub reusable_bytes: u64,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct DesktopNotificationDelivery {
    pub state: DesktopNotificationState,
    /// UTC Unix 秒，与业务通知的发生时间无关。
    pub occurred_at: u64,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DesktopNotificationState {
    Submitting,
    Submitted,
    Unavailable,
    Interrupted,
    Failed,
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct RecoveryStatus {
    pub state: String,
    pub sessions_checked: usize,
    pub issues: usize,
    pub recoverable_turns: usize,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SessionReceipt {
    pub session_id: String,
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_selection: Option<ModelRef>,
}

/// 归档与恢复共用的版本化命令，目标会话由请求路径指定。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionLifecycleCommand {
    pub request_id: RequestId,
    pub idempotency_key: IdempotencyKey,
    pub state_version: i64,
}

impl SessionLifecycleCommand {
    pub fn validate(&self) -> Result<(), ValidationError> {
        if self.request_id.as_str().trim().is_empty() {
            return Err(ValidationError::MissingRequestId);
        }
        if self.idempotency_key.as_str().trim().is_empty() {
            return Err(ValidationError::MissingIdempotencyKey);
        }
        if self.state_version < 0 {
            return Err(ValidationError::InvalidStateVersion);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct SessionLifecycleReceipt {
    pub session_id: String,
    pub state: String,
    pub state_version: i64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct SessionBackupStatus {
    pub last_successful_full_backup_unix_seconds: Option<u64>,
    /// 备份中此会话的最后事件位置，备份未包含该会话时为空。
    #[serde(serialize_with = "serialize_cursor")]
    pub recoverable_cursor: Option<EventCursor>,
    /// 主库当前事件位置，维护状态下为空。
    #[serde(serialize_with = "serialize_cursor")]
    pub current_cursor: Option<EventCursor>,
    /// 只有主库中未备份事件及其时间可核实时才返回。两个相同游标表示已覆盖当前事件。
    pub possible_event_loss_window: Option<PossibleEventLossWindow>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PossibleEventLossWindow {
    pub earliest_unix_millis: u64,
    pub latest_unix_millis: u64,
}

fn serialize_cursor<S: Serializer>(
    cursor: &Option<EventCursor>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    match cursor {
        Some(cursor) => serializer.collect_str(cursor),
        None => serializer.serialize_none(),
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct TurnReceipt {
    pub turn_id: String,
    pub state: String,
    pub state_version: i64,
}

/// 当前 HTTP 审批接口需要回传服务端审批详情中的绑定字段。
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ApprovalBinding {
    pub subject_id: String,
    pub session_id: String,
    pub turn_id: String,
    pub plugin_id: String,
    pub plugin_version: String,
    pub capability: String,
    pub action: String,
    pub parameter_digest: String,
    pub permissions: Vec<String>,
    pub risk: String,
    pub policy_version: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ApprovalReceipt {
    pub approval_id: String,
    pub state: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SessionSnapshot {
    pub session_id: String,
    pub state: String,
    pub state_version: i64,
    pub snapshot_id: Option<String>,
    pub last_sequence: i64,
    pub snapshot_json: Option<String>,
    pub schema_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_selection: Option<ModelRef>,
    /// 创建时记录的保留截止时间，旧版服务或无法解析的历史记录可以省略。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retention_until_unix_seconds: Option<i64>,
    /// 最近一个恢复状态投影。旧服务和没有发生恢复的 Session 可以省略。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recovery: Option<SessionRecovery>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SessionRecovery {
    pub state: SessionRecoveryState,
    pub revision: i64,
    pub issue_code: String,
    #[serde(deserialize_with = "Option::deserialize")]
    pub sequence: Option<i64>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub enum SessionRecoveryState {
    RecoveryError,
    Recovering,
    Active,
}

/// 持久完成事件引用的助手正文。
#[derive(Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct MessageOutput {
    pub session_id: String,
    pub turn_id: String,
    pub message_id: String,
    pub text: String,
}

impl std::fmt::Debug for MessageOutput {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // 正文由调用者显式展示，调试格式仅显示绑定标识。
        formatter
            .debug_struct("MessageOutput")
            .field("session_id", &self.session_id)
            .field("turn_id", &self.turn_id)
            .field("message_id", &self.message_id)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Event {
    pub event_id: String,
    pub event_type: String,
    pub event_version: u32,
    pub durability: Durability,
    pub session_id: SessionId,
    pub turn_id: Option<String>,
    pub sequence: Option<i64>,
    pub stream_sequence: Option<i64>,
    pub cursor: Option<EventCursor>,
    pub payload: Option<Value>,
    pub payload_digest: Option<String>,
    pub occurred_at: String,
}

#[derive(Clone, Debug)]
pub struct EventPage {
    pub session_id: SessionId,
    pub events: Vec<Event>,
    pub next_cursor: Option<EventCursor>,
    pub has_more: bool,
}
