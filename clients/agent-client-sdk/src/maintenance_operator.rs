//! 可信原生启动器的人工维护协议。确认绑定原命令及回环监听地址。

use crate::{
    ClientError,
    transport::{LoopbackTransport, REQUEST_TIMEOUT},
};
use http::{Method, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{fmt, net::SocketAddr, time::Duration};
use zeroize::Zeroizing;

const BASE: &str = "/api/v1/admin/maintenance";
const CONFIRM_TIMEOUT: Duration = Duration::from_secs(90);
// 人工维护的持久修订由 SQLite INTEGER 保存。
const MAX_REVISION: u64 = i64::MAX as u64;

pub struct MaintenanceOperator(LoopbackTransport);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MaintenanceAction {
    Enter,
    Exit,
}

impl MaintenanceAction {
    fn path(self) -> &'static str {
        match self {
            Self::Enter => "/api/v1/admin/maintenance/enter",
            Self::Exit => "/api/v1/admin/maintenance/exit",
        }
    }

    fn completed_phase(self) -> MaintenancePhase {
        match self {
            Self::Enter => MaintenancePhase::Maintenance,
            Self::Exit => MaintenancePhase::Ready,
        }
    }
}

#[derive(Clone)]
pub struct MaintenanceCommand {
    pub action: MaintenanceAction,
    pub expected_revision: u64,
    pub request_id: String,
    pub idempotency_key: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MaintenancePhase {
    Ready,
    Draining,
    Maintenance,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct MaintenanceStatus {
    pub phase: MaintenancePhase,
    pub revision: u64,
}

pub struct MaintenanceConfirmation {
    address: SocketAddr,
    command: MaintenanceCommand,
    token: Zeroizing<String>,
    expires_in_seconds: u64,
}

impl MaintenanceConfirmation {
    pub fn expires_in_seconds(&self) -> u64 {
        self.expires_in_seconds
    }
}

impl fmt::Debug for MaintenanceConfirmation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MaintenanceConfirmation")
            .field("action", &self.command.action)
            .field("expected_revision", &self.command.expected_revision)
            .field("expires_in_seconds", &self.expires_in_seconds)
            .finish_non_exhaustive()
    }
}

#[derive(Deserialize)]
struct Preview {
    state: String,
    confirmation_token: String,
    expires_in_seconds: u64,
}

impl MaintenanceOperator {
    /// 使用启动器显式提供的凭据。
    pub fn from_launcher_token(address: SocketAddr, token: &str) -> Result<Self, ClientError> {
        LoopbackTransport::new(address, Some(token)).map(Self)
    }

    pub async fn status(&self) -> Result<MaintenanceStatus, ClientError> {
        let status: MaintenanceStatus = self
            .0
            .json_with_status(
                Method::GET,
                BASE,
                None,
                REQUEST_TIMEOUT,
                Some(StatusCode::OK),
            )
            .await?;
        if status.revision > MAX_REVISION {
            return Err(ClientError::Protocol("invalid maintenance state revision"));
        }
        Ok(status)
    }

    pub async fn prepare(
        &self,
        command: &MaintenanceCommand,
    ) -> Result<MaintenanceConfirmation, ClientError> {
        if command.expected_revision > MAX_REVISION
            || !valid_identity(&command.request_id)
            || !valid_identity(&command.idempotency_key)
        {
            return Err(ClientError::Protocol("invalid maintenance command binding"));
        }
        let preview: Preview = self.post(command, None).await?;
        let token = Zeroizing::new(preview.confirmation_token);
        if preview.state != "confirmation_required"
            || token.len() != 64
            || !token.bytes().all(|byte| byte.is_ascii_hexdigit())
            || !(1..=60).contains(&preview.expires_in_seconds)
        {
            return Err(ClientError::Protocol("invalid maintenance confirmation"));
        }
        Ok(MaintenanceConfirmation {
            address: self.0.address(),
            command: command.clone(),
            token,
            expires_in_seconds: preview.expires_in_seconds,
        })
    }

    pub async fn confirm(
        &self,
        confirmation: &MaintenanceConfirmation,
    ) -> Result<MaintenanceStatus, ClientError> {
        if confirmation.address != self.0.address() {
            return Err(ClientError::Protocol(
                "maintenance confirmation belongs to another service",
            ));
        }
        let command = &confirmation.command;
        let receipt: MaintenanceStatus = self.post(command, Some(&confirmation.token)).await?;
        if receipt.phase != command.action.completed_phase()
            || receipt.revision <= command.expected_revision
            || receipt.revision > MAX_REVISION
        {
            return Err(ClientError::Protocol(
                "invalid maintenance transition receipt",
            ));
        }
        Ok(receipt)
    }

    async fn post<T: serde::de::DeserializeOwned>(
        &self,
        command: &MaintenanceCommand,
        confirmation: Option<&str>,
    ) -> Result<T, ClientError> {
        let mut body = json!({
            "request_id": command.request_id,
            "idempotency_key": command.idempotency_key,
            "expected_revision": command.expected_revision,
        });
        let (deadline, status) = if let Some(token) = confirmation {
            body["confirmation_token"] = json!(token);
            // 确认进入维护可等待服务排空活动 Turn。
            (CONFIRM_TIMEOUT, StatusCode::OK)
        } else {
            (REQUEST_TIMEOUT, StatusCode::ACCEPTED)
        };
        self.0
            .json_with_status(
                Method::POST,
                command.action.path(),
                Some(body),
                deadline,
                Some(status),
            )
            .await
    }
}

fn valid_identity(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 256 && !value.chars().any(char::is_control)
}
