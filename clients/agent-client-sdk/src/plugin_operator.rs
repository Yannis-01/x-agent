//! 本机插件管理和两阶段确认。管理客户端只调用插件生命周期接口。

use crate::{
    ClientError,
    transport::LoopbackTransport,
    wire::{is_lower_hex_digest, present},
};
use agent_contracts::{IdempotencyKey, RequestId, ValidationError};
use http::{Method, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{fmt, net::SocketAddr, time::Duration};
use zeroize::Zeroizing;

mod emergency;
mod health;
mod wasi_health;
pub use emergency::{
    PluginEmergencyOperator, PluginEmergencyRevocation, PluginEmergencyRevocationProgress,
    PluginEmergencyRevocationReceipt, PluginEmergencyRevocationStatus,
};
pub use health::{
    WorkerBreaker, WorkerConnection, WorkerHealth, WorkerHealthState, WorkerHealthWindow,
};
pub use wasi_health::{WasiHealth, WasiHealthState, WasiResource};

const PREVIEW_TIMEOUT: Duration = Duration::from_secs(10);
const APPLY_TIMEOUT: Duration = Duration::from_secs(120);

pub struct PluginOperator(LoopbackTransport);

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginAction {
    Upgrade,
    Rollback,
    Disable,
}

impl PluginAction {
    fn path_segment(self) -> &'static str {
        match self {
            Self::Upgrade => "upgrade",
            Self::Rollback => "rollback",
            Self::Disable => "disable",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PluginChange {
    pub request_id: RequestId,
    pub idempotency_key: IdempotencyKey,
    pub expected_revision: u64,
    pub target_version: String,
    /// 服务端已安装的完整签名 ZIP 摘要。
    pub package_sha256: String,
}

#[derive(Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct PluginRuntime {
    pub plugin_id: String,
    pub revision: u64,
    pub active_version: Option<String>,
    pub active_package_sha256: Option<String>,
    pub previous_version: Option<String>,
    pub previous_package_sha256: Option<String>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub worker_health: Option<WorkerHealth>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub wasi_health: Option<WasiHealth>,
}

impl PluginRuntime {
    pub fn supports_management(&self) -> bool {
        self.worker_health
            .as_ref()
            .is_none_or(|health| health.managed)
            && self.wasi_health.is_none_or(|health| health.managed)
    }
}

#[derive(Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct PluginChangeReceipt {
    pub plugin_id: String,
    pub action: PluginAction,
    pub revision: u64,
    pub target_version: String,
    pub package_sha256: String,
}

pub struct PluginChangeConfirmation {
    address: SocketAddr,
    plugin_id: String,
    action: PluginAction,
    command: PluginChange,
    token: Zeroizing<String>,
    expires_at_unix_seconds: u64,
    requires_state_migration: bool,
}

impl PluginChangeConfirmation {
    pub fn expires_at_unix_seconds(&self) -> u64 {
        self.expires_at_unix_seconds
    }

    /// 显示原确认挑战是否涉及状态迁移。实际状态及其校验材料由服务端保管。
    pub fn requires_state_migration(&self) -> bool {
        self.requires_state_migration
    }
}

impl fmt::Debug for PluginChangeConfirmation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PluginChangeConfirmation")
            .field("plugin_id", &self.plugin_id)
            .field("action", &self.action)
            .field("expires_at_unix_seconds", &self.expires_at_unix_seconds)
            .finish_non_exhaustive()
    }
}

#[derive(Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
enum WireReply {
    ConfirmationRequired {
        #[serde(flatten)]
        binding: PluginChangeReceipt,
        confirmation_token: String,
        expires_at_unix_seconds: u64,
        #[serde(default)]
        requires_state_migration: bool,
    },
    Applied(WireApplied),
}

#[derive(Deserialize)]
struct WireApplied {
    #[serde(flatten)]
    binding: PluginChangeReceipt,
    // 服务端显式用 null 表达缺少某个版本。缺字段不属于完整的应用回执。
    #[serde(deserialize_with = "Deserialize::deserialize")]
    active_version: Option<String>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    active_package_sha256: Option<String>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    previous_version: Option<String>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    previous_package_sha256: Option<String>,
}

impl WireApplied {
    fn matches_runtime(&self) -> bool {
        let target = (
            Some(self.binding.target_version.as_str()),
            Some(self.binding.package_sha256.as_str()),
        );
        let active = (
            self.active_version.as_deref(),
            self.active_package_sha256.as_deref(),
        );
        let previous = (
            self.previous_version.as_deref(),
            self.previous_package_sha256.as_deref(),
        );
        match self.binding.action {
            PluginAction::Disable => active == (None, None) && previous == target,
            PluginAction::Upgrade | PluginAction::Rollback => {
                active == target
                    && valid_package(&self.previous_version, &self.previous_package_sha256)
            }
        }
    }
}

impl PluginOperator {
    /// 读取系统凭据库中的短期插件运维令牌。
    pub fn from_system_credentials(address: SocketAddr) -> Result<Self, ClientError> {
        let token = agent_local_credentials::plugin_token(address)
            .map_err(|_| ClientError::Protocol("plugin credential storage is unavailable"))?
            .ok_or(ClientError::Protocol(
                "a current managed plugin credential is required",
            ))?;
        Self::from_token(address, token.as_str())
    }

    /// 使用受信任启动器或专用系统凭据提供的本机管理令牌。
    pub fn from_token(address: SocketAddr, token: &str) -> Result<Self, ClientError> {
        LoopbackTransport::new(address, Some(token)).map(Self)
    }

    pub async fn runtime(&self, plugin_id: &str) -> Result<PluginRuntime, ClientError> {
        let runtime: PluginRuntime = self
            .0
            .json_with_status(
                Method::GET,
                &runtime_path(plugin_id, "runtime")?,
                None,
                PREVIEW_TIMEOUT,
                Some(StatusCode::OK),
            )
            .await?;
        if runtime.plugin_id != plugin_id
            || !valid_package(&runtime.active_version, &runtime.active_package_sha256)
            || !valid_package(&runtime.previous_version, &runtime.previous_package_sha256)
            || runtime.worker_health.as_ref().is_some_and(|health| {
                !health.validates(
                    runtime.active_version.is_some(),
                    runtime.previous_version.is_some(),
                    runtime.revision,
                )
            })
            || runtime.wasi_health.is_some_and(|health| {
                runtime.worker_health.is_some()
                    || !health.validates(
                        runtime.active_version.is_some(),
                        runtime.previous_version.is_some(),
                        runtime.revision,
                    )
            })
        {
            return Err(ClientError::Protocol("invalid plugin runtime binding"));
        }
        Ok(runtime)
    }

    /// 获取短期确认凭据。调用方取得用户确认后再提交同一命令。
    pub async fn prepare_change(
        &self,
        plugin_id: &str,
        action: PluginAction,
        command: &PluginChange,
    ) -> Result<PluginChangeConfirmation, ClientError> {
        command.validate()?;
        let reply = self
            .0
            .json_with_status(
                Method::POST,
                &runtime_path(plugin_id, action.path_segment())?,
                Some(command.payload()),
                PREVIEW_TIMEOUT,
                Some(StatusCode::ACCEPTED),
            )
            .await?;
        let WireReply::ConfirmationRequired {
            binding,
            confirmation_token,
            expires_at_unix_seconds,
            requires_state_migration,
        } = reply
        else {
            return Err(ClientError::Protocol(
                "expected a plugin confirmation challenge",
            ));
        };
        let token = Zeroizing::new(confirmation_token);
        if !binding.matches(plugin_id, action, command)
            || binding.revision != command.expected_revision
            || expires_at_unix_seconds == 0
            || !is_lower_hex_digest(&token)
        {
            return Err(ClientError::Protocol("invalid plugin confirmation binding"));
        }
        Ok(PluginChangeConfirmation {
            address: self.0.address(),
            plugin_id: plugin_id.to_owned(),
            action,
            command: command.clone(),
            token,
            expires_at_unix_seconds,
            requires_state_migration,
        })
    }

    /// 确认失败可用原对象查询或重放回执。每次提交都复用相同的令牌和幂等键。
    pub async fn confirm_change(
        &self,
        confirmation: &PluginChangeConfirmation,
    ) -> Result<PluginChangeReceipt, ClientError> {
        if confirmation.address != self.0.address() {
            return Err(ClientError::Protocol(
                "plugin confirmation belongs to another service",
            ));
        }
        let command = &confirmation.command;
        let mut payload = command.payload();
        payload["confirmation_token"] = json!(confirmation.token.as_str());
        let reply = self
            .0
            .json_with_status(
                Method::POST,
                &runtime_path(&confirmation.plugin_id, confirmation.action.path_segment())?,
                Some(payload),
                APPLY_TIMEOUT,
                Some(StatusCode::ACCEPTED),
            )
            .await?;
        let WireReply::Applied(applied) = reply else {
            return Err(ClientError::Protocol("expected a plugin change receipt"));
        };
        if !applied
            .binding
            .matches(&confirmation.plugin_id, confirmation.action, command)
            || Some(applied.binding.revision) != command.expected_revision.checked_add(1)
            || !applied.matches_runtime()
        {
            return Err(ClientError::Protocol(
                "invalid plugin change receipt binding",
            ));
        }
        Ok(applied.binding)
    }
}

impl PluginChange {
    fn validate(&self) -> Result<(), ClientError> {
        if self.request_id.as_str().trim().is_empty() {
            return Err(ClientError::InvalidCommand(
                ValidationError::MissingRequestId,
            ));
        }
        if self.idempotency_key.as_str().trim().is_empty() {
            return Err(ClientError::InvalidCommand(
                ValidationError::MissingIdempotencyKey,
            ));
        }
        if [self.request_id.as_str(), self.idempotency_key.as_str()]
            .into_iter()
            .any(|value| value.len() > 128 || value.chars().any(char::is_control))
        {
            return Err(ClientError::Protocol("invalid plugin request identifier"));
        }
        if !valid_component(&self.target_version) || !is_lower_hex_digest(&self.package_sha256) {
            return Err(ClientError::Protocol(
                "expected an installed plugin version and ZIP SHA-256",
            ));
        }
        Ok(())
    }

    fn payload(&self) -> Value {
        json!({
            "request_id": self.request_id.as_str(),
            "idempotency_key": self.idempotency_key.as_str(),
            "expected_revision": self.expected_revision,
            "target_version": self.target_version,
            "package_sha256": self.package_sha256,
        })
    }
}

impl PluginChangeReceipt {
    fn matches(&self, plugin_id: &str, action: PluginAction, command: &PluginChange) -> bool {
        self.plugin_id == plugin_id
            && self.action == action
            && self.target_version == command.target_version
            && self.package_sha256 == command.package_sha256
    }
}

fn runtime_path(plugin_id: &str, action: &str) -> Result<String, ClientError> {
    if !valid_component(plugin_id) {
        return Err(ClientError::Protocol("invalid plugin identifier"));
    }
    Ok(format!("/api/v1/plugins/{plugin_id}/{action}"))
}

fn valid_package(version: &Option<String>, sha256: &Option<String>) -> bool {
    match (version.as_deref(), sha256.as_deref()) {
        (Some(version), Some(digest)) => valid_component(version) && is_lower_hex_digest(digest),
        (None, None) => true,
        _ => false,
    }
}

pub(crate) fn valid_component(value: &str) -> bool {
    (1..=128).contains(&value.len())
        && !matches!(value, "." | "..")
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'+' | b'.'))
}
