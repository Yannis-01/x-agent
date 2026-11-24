//! 当前主体的安全通知投影和可重放确认契约。

use serde::Serialize;

#[derive(Debug, Serialize)]
pub struct InboxNotification {
    pub notification_id: String,
    pub event_id: String,
    pub session_id: Option<String>,
    pub turn_id: Option<String>,
    pub category: String,
    pub state: String,
    pub occurred_at: String,
    pub resource_version: i64,
    pub severity: &'static str,
    pub title: &'static str,
    pub suggested_action: &'static str,
}

#[derive(Clone, Copy)]
pub struct OwnerNotificationAck<'a> {
    pub notification_id: &'a str,
    pub event_id: &'a str,
    pub subject_id: &'a str,
    pub device_id: Option<&'a str>,
    pub resource_version: i64,
    pub request_id: &'a str,
    pub idempotency_key: &'a str,
}

#[derive(Debug, Eq, PartialEq, Serialize)]
pub struct NotificationAckReceipt {
    pub notification_id: String,
    pub event_id: String,
    pub state: &'static str,
    pub resource_version: i64,
    pub acknowledged_at: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NotificationStoreError {
    NotFound,
    Conflict,
    Unavailable,
}

/// 只返回已发布且仍有效的通知。确认复核设备归属和版本，并在同一事务内写入审计。
pub trait NotificationInbox: Send + Sync {
    fn check_health(&self) -> Result<(), NotificationStoreError>;
    fn list(
        &self,
        owner: &str,
        after: Option<&str>,
        limit: u32,
    ) -> Result<Vec<InboxNotification>, NotificationStoreError>;
    fn acknowledge(
        &self,
        command: OwnerNotificationAck<'_>,
    ) -> Result<NotificationAckReceipt, NotificationStoreError>;
}
