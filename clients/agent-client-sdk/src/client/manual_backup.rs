//! 手动全量备份的两阶段命令及回执。

use super::Client;
use crate::{ClientError, wire::is_lower_hex_digest};
use agent_contracts::{IdempotencyKey, RequestId, ValidationError};
use http::Method;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{fmt, net::SocketAddr, time::Duration};
use zeroize::Zeroizing;

const PATH: &str = "/api/v1/backups";
const BACKUP_TIMEOUT: Duration = Duration::from_secs(300);

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BackupCommand {
    pub request_id: RequestId,
    pub idempotency_key: IdempotencyKey,
}

/// 在内存中保留确认令牌、请求标识和原服务端地址，便于重试并禁止混用。
pub struct BackupConfirmation {
    command: BackupCommand,
    address: SocketAddr,
    token: Zeroizing<String>,
    expires_in_seconds: u64,
}

impl BackupConfirmation {
    /// 返回获取令牌时服务端报告的剩余有效期。
    pub fn expires_in_seconds(&self) -> u64 {
        self.expires_in_seconds
    }
}

impl fmt::Debug for BackupConfirmation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BackupConfirmation")
            .field("expires_in_seconds", &self.expires_in_seconds)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct BackupReport {
    pub state: &'static str,
    pub backup_id: String,
    pub completed_at_unix_seconds: u64,
    pub file_size_bytes: u64,
    pub sha256: String,
}

#[derive(Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
enum WireBackupReport {
    ConfirmationRequired {
        confirmation_token: String,
        expires_in_seconds: u64,
    },
    Completed {
        backup_id: String,
        completed_at_unix_seconds: u64,
        file_size_bytes: u64,
        sha256: String,
    },
}

impl Client {
    /// 获取短期确认凭据。调用方取得用户确认后再提交备份。
    pub async fn prepare_backup(
        &self,
        command: &BackupCommand,
    ) -> Result<BackupConfirmation, ClientError> {
        let request_id = command.request_id.as_str();
        let idempotency_key = command.idempotency_key.as_str();
        if request_id.trim().is_empty() {
            return Err(ClientError::InvalidCommand(
                ValidationError::MissingRequestId,
            ));
        }
        if idempotency_key.trim().is_empty() {
            return Err(ClientError::InvalidCommand(
                ValidationError::MissingIdempotencyKey,
            ));
        }
        let reply = self
            .transport
            .json(
                Method::POST,
                PATH,
                Some(json!({"request_id": request_id, "idempotency_key": idempotency_key})),
            )
            .await?;
        let WireBackupReport::ConfirmationRequired {
            confirmation_token,
            expires_in_seconds,
        } = reply
        else {
            return Err(ClientError::Protocol(
                "expected a backup confirmation challenge",
            ));
        };
        let token = Zeroizing::new(confirmation_token);
        if !is_lower_hex_digest(&token) || !(1..=60).contains(&expires_in_seconds) {
            return Err(ClientError::Protocol(
                "invalid backup confirmation challenge",
            ));
        }
        Ok(BackupConfirmation {
            command: command.clone(),
            address: self.transport.address(),
            token,
            expires_in_seconds,
        })
    }

    /// 用户确认后生成全量备份。重试沿用同一凭据和命令，服务端判断回执状态。
    pub async fn confirm_backup(
        &self,
        confirmation: &BackupConfirmation,
    ) -> Result<BackupReport, ClientError> {
        if confirmation.address != self.transport.address() {
            return Err(ClientError::Protocol(
                "backup confirmation belongs to another service",
            ));
        }
        let command = &confirmation.command;
        let reply = self
            .transport
            .json_with_timeout(
                Method::POST,
                PATH,
                Some(json!({
                    "request_id": command.request_id.as_str(),
                    "idempotency_key": command.idempotency_key.as_str(),
                    "confirmation_token": confirmation.token.as_str(),
                })),
                BACKUP_TIMEOUT,
            )
            .await?;
        let WireBackupReport::Completed {
            backup_id,
            completed_at_unix_seconds,
            file_size_bytes,
            sha256,
        } = reply
        else {
            return Err(ClientError::Protocol("expected a completed backup receipt"));
        };
        // 发布目录 ID 绑定原幂等键，校验回执没有引用其他备份。
        let expected_id = format!(
            "manual-{:x}",
            Sha256::digest(command.idempotency_key.as_str().as_bytes())
        );
        if backup_id != expected_id || file_size_bytes == 0 || !is_lower_hex_digest(&sha256) {
            return Err(ClientError::Protocol("invalid completed backup receipt"));
        }
        Ok(BackupReport {
            state: "completed",
            backup_id,
            completed_at_unix_seconds,
            file_size_bytes,
            sha256,
        })
    }
}
