//! 使用可信启动器或专用托管令牌请求单个签名包的紧急撤销。

use super::{APPLY_TIMEOUT, runtime_path, valid_component};
use crate::{ClientError, transport::LoopbackTransport, wire::is_lower_hex_digest};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::net::SocketAddr;

const RECEIPT_LIMIT: usize = 2048;
const MAX_REVOCATION_TIME: u64 = 253_402_300_799;

/// 仅提供紧急撤销的原生客户端。接受显式启动器令牌或独立应急凭据。
pub struct PluginEmergencyOperator(LoopbackTransport);

#[derive(Clone)]
pub struct PluginEmergencyRevocation {
    pub version: String,
    /// 完整已安装签名 ZIP 的 SHA-256。
    pub package_sha256: String,
    pub reason: String,
}

#[derive(Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PluginEmergencyRevocationReceipt {
    pub plugin_id: String,
    pub version: String,
    pub package_sha256: String,
    pub revoked_at_unix_seconds: u64,
    pub status: PluginEmergencyRevocationStatus,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginEmergencyRevocationStatus {
    Revoked,
}

/// 服务报告的有限撤销进度。两种情况均需重发原请求复验。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PluginEmergencyRevocationProgress {
    VisibleSyncUnconfirmed,
    RecordedPendingConfirmation,
}

impl PluginEmergencyRevocationProgress {
    /// 只解析紧急撤销调用返回的受控 503 字段。
    pub fn from_error(error: &ClientError) -> Option<Self> {
        let ClientError::Api(problem) = error else {
            return None;
        };
        if problem.status != 503
            || problem.code != "unavailable"
            || problem.reported_retryable() != Some(true)
        {
            return None;
        }
        match problem.details.get("revocation_state")?.as_str()? {
            "visible_sync_unconfirmed" => Some(Self::VisibleSyncUnconfirmed),
            "recorded_pending_confirmation" => Some(Self::RecordedPendingConfirmation),
            _ => None,
        }
    }
}

impl PluginEmergencyOperator {
    pub fn from_launcher_token(address: SocketAddr, token: &str) -> Result<Self, ClientError> {
        LoopbackTransport::new(address, Some(token)).map(Self)
    }

    /// 只读取同一监听地址的托管应急槽。
    pub fn from_system_credentials(address: SocketAddr) -> Result<Self, ClientError> {
        if !address.ip().is_loopback() {
            return Err(ClientError::NonLoopback);
        }
        let token = agent_local_credentials::plugin_emergency_token(address)
            .map_err(|_| {
                ClientError::Protocol(
                    "managed emergency credential storage is unavailable. A trusted launcher can supply CODEAGENT_BEARER_TOKEN.",
                )
            })?
            .ok_or(ClientError::Protocol(
                "a current managed emergency credential or trusted launcher CODEAGENT_BEARER_TOKEN is required",
            ))?;
        LoopbackTransport::new(address, Some(token.as_str())).map(Self)
    }

    /// 调用表示确认撤销。结果未确认时，调用方可用相同参数重放原命令。
    pub async fn revoke(
        &self,
        plugin_id: &str,
        command: &PluginEmergencyRevocation,
    ) -> Result<PluginEmergencyRevocationReceipt, ClientError> {
        if !valid_component(&command.version)
            || !is_lower_hex_digest(&command.package_sha256)
            || command.reason.trim().is_empty()
            || command.reason.len() > 256
            || command.reason.chars().any(char::is_control)
        {
            return Err(ClientError::Protocol(
                "invalid emergency revocation command",
            ));
        }
        let path = runtime_path(plugin_id, "emergency-revoke")?;
        let receipt: PluginEmergencyRevocationReceipt = self
            .0
            .post_json_receipt(
                &path,
                json!({
                    "version": command.version,
                    "package_sha256": command.package_sha256,
                    "reason": command.reason,
                    "confirm": true,
                }),
                APPLY_TIMEOUT,
                RECEIPT_LIMIT,
            )
            .await?;
        if receipt.plugin_id != plugin_id
            || receipt.version != command.version
            || receipt.package_sha256 != command.package_sha256
            || !(1..=MAX_REVOCATION_TIME).contains(&receipt.revoked_at_unix_seconds)
        {
            return Err(ClientError::Protocol(
                "invalid emergency revocation receipt binding",
            ));
        }
        Ok(receipt)
    }
}
