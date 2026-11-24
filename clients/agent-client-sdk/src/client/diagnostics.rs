//! 脱敏诊断导出的两阶段命令与固定回环归档下载。

use super::Client;
use crate::{
    ClientError,
    wire::{is_lower_hex_digest, unexpired_unix_seconds},
};
use agent_contracts::{IdempotencyKey, RequestId};
use bytes::Bytes;
use http::{Method, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{fmt, net::SocketAddr, time::Duration};
use zeroize::Zeroizing;

const PREPARE_PATH: &str = "/api/v1/diagnostics/export";
const EXPORT_PREFIX: &str = "/api/v1/diagnostics/exports/";
const MAX_ARCHIVE_BYTES: usize = 128 * 1024;
const EXPORT_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiagnosticsExportCommand {
    pub request_id: RequestId,
    pub idempotency_key: IdempotencyKey,
}

/// 在内存中保留确认令牌和命令身份，重复确认使用原对象。
pub struct DiagnosticsExportConfirmation {
    address: SocketAddr,
    command: DiagnosticsExportCommand,
    token: Zeroizing<String>,
    expires_at_unix_seconds: u64,
}

impl DiagnosticsExportConfirmation {
    pub fn expires_at_unix_seconds(&self) -> u64 {
        self.expires_at_unix_seconds
    }
}

impl fmt::Debug for DiagnosticsExportConfirmation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("DiagnosticsExportConfirmation")
            .field("expires_at_unix_seconds", &self.expires_at_unix_seconds)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Eq, PartialEq, Serialize)]
pub struct DiagnosticsExportReceipt {
    #[serde(skip)]
    address: SocketAddr,
    state: &'static str,
    export_id: String,
    sha256: String,
    size_bytes: usize,
    expires_at_unix_seconds: u64,
}

impl DiagnosticsExportReceipt {
    pub fn export_id(&self) -> &str {
        &self.export_id
    }
    pub fn sha256(&self) -> &str {
        &self.sha256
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
    state: String,
    confirmation_token: String,
    expires_at_unix_seconds: u64,
}

#[derive(Deserialize)]
struct WireReceipt {
    state: String,
    export_id: String,
    download_path: String,
    sha256: String,
    size_bytes: usize,
    expires_at_unix_seconds: u64,
}

impl Client {
    /// 申请诊断导出确认。用户明确确认后，调用方再提交该对象。
    pub async fn prepare_diagnostics_export(
        &self,
        command: &DiagnosticsExportCommand,
    ) -> Result<DiagnosticsExportConfirmation, ClientError> {
        if !valid_id(command.request_id.as_str()) || !valid_id(command.idempotency_key.as_str()) {
            return Err(ClientError::Protocol("invalid diagnostics export command"));
        }
        let response: WireConfirmation = self.transport.json_with_status(Method::POST, PREPARE_PATH,
            Some(json!({"request_id":command.request_id.as_str(), "idempotency_key":command.idempotency_key.as_str()})),
            EXPORT_TIMEOUT, Some(StatusCode::ACCEPTED)).await?;
        let token = Zeroizing::new(response.confirmation_token);
        if response.state != "confirmation_required"
            || !is_lower_hex_digest(&token)
            || !unexpired_unix_seconds(response.expires_at_unix_seconds)
        {
            return Err(ClientError::Protocol(
                "invalid diagnostics export confirmation",
            ));
        }
        Ok(DiagnosticsExportConfirmation {
            address: self.transport.address(),
            command: command.clone(),
            token,
            expires_at_unix_seconds: response.expires_at_unix_seconds,
        })
    }

    /// 使用原服务、命令及确认令牌生成 ZIP，服务核对发起确认的设备身份。
    pub async fn confirm_diagnostics_export(
        &self,
        confirmation: &DiagnosticsExportConfirmation,
    ) -> Result<DiagnosticsExportReceipt, ClientError> {
        if confirmation.address != self.transport.address() {
            return Err(ClientError::Protocol(
                "diagnostics confirmation belongs to another service",
            ));
        }
        // 未收到上次响应时，服务可在 ZIP 有效期内重放已提交回执。
        let response: WireReceipt = self
            .transport
            .json_with_status(
                Method::POST,
                PREPARE_PATH,
                Some(json!({
                    "request_id":confirmation.command.request_id.as_str(),
                    "idempotency_key":confirmation.command.idempotency_key.as_str(),
                    "confirmation_token":confirmation.token.as_str(),
                })),
                EXPORT_TIMEOUT,
                Some(StatusCode::ACCEPTED),
            )
            .await?;
        if response.state != "ready"
            || !is_lower_hex_digest(&response.sha256)
            || !(4..=MAX_ARCHIVE_BYTES).contains(&response.size_bytes)
            || !unexpired_unix_seconds(response.expires_at_unix_seconds)
            || response.download_path != download_path(&response.export_id)?
        {
            return Err(ClientError::Protocol("invalid diagnostics export receipt"));
        }
        Ok(DiagnosticsExportReceipt {
            address: confirmation.address,
            state: "ready",
            export_id: response.export_id,
            sha256: response.sha256,
            size_bytes: response.size_bytes,
            expires_at_unix_seconds: response.expires_at_unix_seconds,
        })
    }

    /// 从固定回环路由取得归档，返回前验证长度和完整归档 SHA-256。
    pub async fn download_diagnostics_export(
        &self,
        receipt: &DiagnosticsExportReceipt,
    ) -> Result<Bytes, ClientError> {
        if receipt.address != self.transport.address()
            || !unexpired_unix_seconds(receipt.expires_at_unix_seconds)
        {
            return Err(ClientError::Protocol(
                "diagnostics handle is expired or belongs to another service",
            ));
        }
        let bytes = self
            .transport
            .download_zip(&download_path(&receipt.export_id)?, receipt.size_bytes)
            .await?;
        if format!("{:x}", Sha256::digest(&bytes)) != receipt.sha256 {
            return Err(ClientError::Protocol(
                "diagnostics archive checksum does not match its receipt",
            ));
        }
        Ok(bytes)
    }
}

fn valid_id(value: &str) -> bool {
    value.len() <= 256 && !value.trim().is_empty() && !value.chars().any(char::is_control)
}

fn download_path(id: &str) -> Result<String, ClientError> {
    if !is_lower_hex_digest(id) {
        return Err(ClientError::Protocol("invalid diagnostics export handle"));
    }
    Ok(format!("{EXPORT_PREFIX}{id}"))
}
