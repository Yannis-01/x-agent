//! 会话导出回执及可信回环下载。确认令牌限于原命令和服务地址。

use super::{Client, session_path};
use crate::{
    ClientError, SessionLifecycleCommand,
    wire::{is_lower_hex_digest, unexpired_unix_seconds},
};
use agent_contracts::SessionId;
use bytes::Bytes;
use http::{Method, StatusCode};
use serde::{Deserialize, Serialize, Serializer};
use serde_json::json;
use std::{fmt, net::SocketAddr, time::Duration};
use zeroize::Zeroizing;

const MAX_ARCHIVE_BYTES: usize = 20 * 1024 * 1024;
const CONFIRM_TIMEOUT: Duration = Duration::from_secs(60);

pub struct SessionExportConfirmation {
    address: SocketAddr,
    session: SessionId,
    command: SessionLifecycleCommand,
    token: Zeroizing<String>,
    expires_at_unix_seconds: u64,
}

impl SessionExportConfirmation {
    pub fn expires_at_unix_seconds(&self) -> u64 {
        self.expires_at_unix_seconds
    }
}

impl fmt::Debug for SessionExportConfirmation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SessionExportConfirmation")
            .field("session", &self.session)
            .field("expires_at_unix_seconds", &self.expires_at_unix_seconds)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Eq, PartialEq, Serialize)]
pub struct SessionExportReceipt {
    #[serde(skip)]
    address: SocketAddr,
    #[serde(serialize_with = "serialize_session_id")]
    session_id: SessionId,
    state: &'static str,
    state_version: i64,
    export_id: String,
    size_bytes: usize,
    expires_at_unix_seconds: u64,
}

fn serialize_session_id<S: Serializer>(id: &SessionId, output: S) -> Result<S::Ok, S::Error> {
    output.serialize_str(id.as_str())
}

impl SessionExportReceipt {
    pub fn session_id(&self) -> &SessionId {
        &self.session_id
    }
    pub fn state_version(&self) -> i64 {
        self.state_version
    }
    pub fn export_id(&self) -> &str {
        &self.export_id
    }
    pub fn size_bytes(&self) -> usize {
        self.size_bytes
    }
    pub fn expires_at_unix_seconds(&self) -> u64 {
        self.expires_at_unix_seconds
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

#[derive(Deserialize)]
struct WireReceipt {
    session_id: String,
    state: String,
    state_version: i64,
    export_id: String,
    download_path: String,
    size_bytes: usize,
    expires_at_unix_seconds: u64,
}

impl Client {
    /// 申请导出挑战。调用方取得用户二次确认后提交原确认对象。
    pub async fn prepare_session_export(
        &self,
        session: &SessionId,
        command: &SessionLifecycleCommand,
    ) -> Result<SessionExportConfirmation, ClientError> {
        command.validate().map_err(ClientError::InvalidCommand)?;
        let path = export_path(session, "/export")?;
        let response: WireConfirmation = self
            .transport
            .json_with_status(
                Method::POST,
                &path,
                Some(json!({
                    "request_id": command.request_id.as_str(),
                    "idempotency_key": command.idempotency_key.as_str(),
                    "state_version": command.state_version,
                })),
                CONFIRM_TIMEOUT,
                Some(StatusCode::ACCEPTED),
            )
            .await?;
        let token = Zeroizing::new(response.confirmation_token);
        if response.session_id != session.as_str()
            || response.state != "confirmation_required"
            || response.state_version != command.state_version
            || !unexpired_unix_seconds(response.expires_at_unix_seconds)
            || !is_lower_hex_digest(&token)
        {
            return Err(ClientError::Protocol(
                "export confirmation does not match the command",
            ));
        }
        Ok(SessionExportConfirmation {
            address: self.transport.address(),
            session: session.clone(),
            command: command.clone(),
            token,
            expires_at_unix_seconds: response.expires_at_unix_seconds,
        })
    }

    /// 使用原会话、版本与幂等标识发布 ZIP。重试使用同一确认对象。
    pub async fn confirm_session_export(
        &self,
        confirmation: &SessionExportConfirmation,
    ) -> Result<SessionExportReceipt, ClientError> {
        if confirmation.address != self.transport.address() {
            return Err(ClientError::Protocol(
                "export confirmation belongs to another service",
            ));
        }
        // 到期由服务判定。前一次确认若已发布 ZIP，回执可能被重放至下载句柄到期。
        let session = &confirmation.session;
        let command = &confirmation.command;
        let path = export_path(session, "/export")?;
        let response: WireReceipt = self
            .transport
            .json_with_status(
                Method::POST,
                &path,
                Some(json!({
                    "request_id": command.request_id.as_str(),
                    "idempotency_key": command.idempotency_key.as_str(),
                    "state_version": command.state_version,
                    "confirmation_token": confirmation.token.as_str(),
                })),
                CONFIRM_TIMEOUT,
                Some(StatusCode::ACCEPTED),
            )
            .await?;
        if response.session_id != session.as_str()
            || response.state != "ready"
            || response.state_version != command.state_version
            || !unexpired_unix_seconds(response.expires_at_unix_seconds)
            || !(4..=MAX_ARCHIVE_BYTES).contains(&response.size_bytes)
            || response.download_path != download_path(session, &response.export_id)?
        {
            return Err(ClientError::Protocol(
                "export receipt does not match the command",
            ));
        }
        Ok(SessionExportReceipt {
            address: self.transport.address(),
            session_id: session.clone(),
            state: "ready",
            state_version: response.state_version,
            export_id: response.export_id,
            size_bytes: response.size_bytes,
            expires_at_unix_seconds: response.expires_at_unix_seconds,
        })
    }

    /// 从当前会话的固定回环路由读取 ZIP，保存由调用方负责。
    pub async fn download_session_export(
        &self,
        session: &SessionId,
        receipt: &SessionExportReceipt,
    ) -> Result<Bytes, ClientError> {
        if session != &receipt.session_id
            || self.transport.address() != receipt.address
            || !unexpired_unix_seconds(receipt.expires_at_unix_seconds)
        {
            return Err(ClientError::Protocol(
                "export handle is expired or belongs to another Session or service",
            ));
        }
        let path = download_path(session, &receipt.export_id)?;
        self.transport.download_zip(&path, receipt.size_bytes).await
    }
}

fn export_path(session: &SessionId, suffix: &str) -> Result<String, ClientError> {
    if session.as_str().len() > 256 || matches!(session.as_str(), "." | "..") {
        return Err(ClientError::Protocol("invalid Session ID"));
    }
    session_path(session, suffix)
}

fn download_path(session: &SessionId, id: &str) -> Result<String, ClientError> {
    if !is_lower_hex_digest(id) {
        return Err(ClientError::Protocol("invalid Session export handle"));
    }
    export_path(session, &format!("/exports/{id}"))
}
