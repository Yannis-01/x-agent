//! 通知收件箱与确认协议。确认操作只更新通知本身。

use super::{Client, encode};
use crate::{ClientError, transport::LoopbackTransport};
use http::Method;
use serde::{Deserialize, Serialize};
use serde_json::json;

#[derive(Debug, Deserialize, Serialize)]
pub struct InboxNotification {
    pub notification_id: String,
    pub event_id: String,
    #[serde(deserialize_with = "Option::deserialize")]
    pub session_id: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub turn_id: Option<String>,
    pub category: String,
    pub state: String,
    pub occurred_at: String,
    pub resource_version: i64,
    pub severity: String,
    pub title: String,
    pub suggested_action: String,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct NotificationPage {
    pub notifications: Vec<InboxNotification>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub next_after: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct NotificationAcknowledgement {
    pub event_id: String,
    pub resource_version: i64,
    pub request_id: String,
    pub idempotency_key: String,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct NotificationAckReceipt {
    pub notification_id: String,
    pub event_id: String,
    pub resource_version: i64,
    pub acknowledged_at: String,
    pub state: String,
}

impl Client {
    /// 按通知标识分页拉取当前主体尚待确认的通知。
    pub async fn list_notifications(
        &self,
        after: Option<&str>,
        limit: u32,
    ) -> Result<NotificationPage, ClientError> {
        self.transport.list_notifications(after, limit).await
    }

    /// 用展示时的事件和资源版本确认通知，重复提交可以重取原回执。
    pub async fn acknowledge_notification(
        &self,
        notification_id: &str,
        command: &NotificationAcknowledgement,
    ) -> Result<NotificationAckReceipt, ClientError> {
        self.transport
            .acknowledge_notification(notification_id, command)
            .await
    }
}

impl LoopbackTransport {
    pub(crate) async fn list_notifications(
        &self,
        after: Option<&str>,
        limit: u32,
    ) -> Result<NotificationPage, ClientError> {
        if !(1..=100).contains(&limit) || after.is_some_and(|after| !valid_id(after)) {
            return Err(ClientError::Protocol("invalid notification page boundary"));
        }
        let mut path = format!("/api/v1/notifications?limit={limit}");
        if let Some(after) = after {
            path.push_str("&after=");
            path.push_str(&encode(after));
        }
        let page: NotificationPage = self.json(Method::GET, &path, None).await?;
        let mut position = after.unwrap_or_default();
        for entry in &page.notifications {
            let id = entry.notification_id.as_str();
            if !valid_path_id(id)
                || id <= position
                || !valid_id(&entry.event_id)
                || entry.session_id.as_deref().is_some_and(|id| !valid_id(id))
                || entry.turn_id.as_deref().is_some_and(|id| !valid_id(id))
                || (entry.session_id.is_none() && entry.turn_id.is_some())
                || entry.resource_version < 0
                || entry.state != "pending"
                || ![
                    &entry.category,
                    &entry.severity,
                    &entry.title,
                    &entry.suggested_action,
                    &entry.occurred_at,
                ]
                .into_iter()
                .all(|value| valid_id(value))
            {
                return Err(ClientError::Protocol("invalid notification entry"));
            }
            position = id;
        }
        if page.notifications.len() > limit as usize
            || page
                .next_after
                .as_deref()
                .is_some_and(|next| page.notifications.len() != limit as usize || next != position)
        {
            return Err(ClientError::Protocol("invalid notification continuation"));
        }
        Ok(page)
    }

    pub(crate) async fn acknowledge_notification(
        &self,
        notification_id: &str,
        command: &NotificationAcknowledgement,
    ) -> Result<NotificationAckReceipt, ClientError> {
        if !valid_path_id(notification_id)
            || !valid_id(&command.event_id)
            || !valid_id(&command.request_id)
            || !valid_id(&command.idempotency_key)
            || command.resource_version < 0
        {
            return Err(ClientError::Protocol(
                "invalid notification acknowledgement",
            ));
        }
        let path = format!(
            "/api/v1/notifications/{}/acknowledge",
            encode(notification_id)
        );
        let receipt: NotificationAckReceipt =
            self.json(Method::POST, &path, Some(json!(command))).await?;
        // 回执必须匹配实际展示的版本。否则消费端应重新拉取收件箱。
        if receipt.notification_id != notification_id
            || receipt.event_id != command.event_id
            || receipt.resource_version != command.resource_version
            || receipt.state != "acknowledged"
            || !valid_id(&receipt.acknowledged_at)
        {
            return Err(ClientError::Protocol(
                "invalid notification acknowledgement receipt",
            ));
        }
        Ok(receipt)
    }
}

fn valid_id(value: &str) -> bool {
    value.len() <= 512 && !value.trim().is_empty() && !value.chars().any(char::is_control)
}

fn valid_path_id(value: &str) -> bool {
    valid_id(value) && !matches!(value, "." | "..")
}
