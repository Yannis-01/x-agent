//! 会话删除的两次请求使用同一命令绑定。令牌只用于第二次请求。

use super::{Client, session_path};
use crate::{ClientError, SessionLifecycleCommand, SessionLifecycleReceipt};
use agent_contracts::SessionId;
use http::Method;
use serde::Deserialize;
use serde_json::json;
use std::fmt;

pub struct SessionDeleteConfirmation {
    session: SessionId,
    command: SessionLifecycleCommand,
    token: String,
    expires_at_unix_seconds: u64,
}

impl SessionDeleteConfirmation {
    pub fn expires_at_unix_seconds(&self) -> u64 {
        self.expires_at_unix_seconds
    }
}

impl fmt::Debug for SessionDeleteConfirmation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SessionDeleteConfirmation")
            .field("session", &self.session)
            .field("expires_at_unix_seconds", &self.expires_at_unix_seconds)
            .finish_non_exhaustive()
    }
}

#[derive(Deserialize)]
struct WireConfirmation {
    session_id: String,
    state: String,
    state_version: i64,
    confirmation_token: String,
    expires_at_unix_seconds: u64,
}

impl Client {
    /// 取得短期删除令牌。调用方展示确认提示后才能调用确认方法。
    pub async fn prepare_session_delete(
        &self,
        session: &SessionId,
        command: &SessionLifecycleCommand,
    ) -> Result<SessionDeleteConfirmation, ClientError> {
        command.validate().map_err(ClientError::InvalidCommand)?;
        let path = session_path(session, "/delete")?;
        let response: WireConfirmation = self
            .transport
            .json(
                Method::POST,
                &path,
                Some(json!({
                    "request_id": command.request_id.as_str(),
                    "idempotency_key": command.idempotency_key.as_str(),
                    "state_version": command.state_version,
                })),
            )
            .await?;
        if response.session_id != session.as_str()
            || response.state != "confirmation_required"
            || response.state_version != command.state_version
            || response.expires_at_unix_seconds == 0
            || response.confirmation_token.len() != 64
            || !response
                .confirmation_token
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        {
            return Err(ClientError::Protocol(
                "delete confirmation does not match the command",
            ));
        }
        Ok(SessionDeleteConfirmation {
            session: session.clone(),
            command: command.clone(),
            token: response.confirmation_token,
            expires_at_unix_seconds: response.expires_at_unix_seconds,
        })
    }

    /// 使用原令牌确认。重试提交同一命令，服务端重放已持久化的回执。
    pub async fn confirm_session_delete(
        &self,
        confirmation: &SessionDeleteConfirmation,
    ) -> Result<SessionLifecycleReceipt, ClientError> {
        let path = session_path(&confirmation.session, "/delete")?;
        let command = &confirmation.command;
        let receipt: SessionLifecycleReceipt = self
            .transport
            .json(
                Method::POST,
                &path,
                Some(json!({
                    "request_id": command.request_id.as_str(),
                    "idempotency_key": command.idempotency_key.as_str(),
                    "state_version": command.state_version,
                    "confirmation_token": confirmation.token,
                })),
            )
            .await?;
        if receipt.session_id != confirmation.session.as_str()
            || receipt.state != "Deleted"
            || Some(receipt.state_version) != command.state_version.checked_add(1)
        {
            return Err(ClientError::Protocol(
                "delete receipt does not match the command",
            ));
        }
        Ok(receipt)
    }
}
