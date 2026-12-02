//! 专用本机 Profile 运维客户端。预览和确认固定同一命令与监听地址。

use crate::{
    ClientError,
    transport::{LoopbackTransport, REQUEST_TIMEOUT},
    wire::is_lower_hex_digest,
};
use http::{Method, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeMap, fmt, net::SocketAddr};
use zeroize::Zeroizing;

const BASE: &str = "/api/v1/admin/profile";
const MAX_YAML: usize = 64 * 1024;

pub struct ProfileOperator(pub(crate) LoopbackTransport);

#[derive(Clone)]
pub enum ProfileChange {
    Update(String),
    Rollback,
}

#[derive(Clone)]
pub struct ProfileCommand {
    pub expected_revision: u64,
    pub request_id: String,
    pub idempotency_key: String,
    pub change: ProfileChange,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct ProfileStatus {
    pub revision: u64,
    pub snapshot_id: String,
    #[serde(deserialize_with = "Option::deserialize")]
    pub previous_snapshot_id: Option<String>,
    pub schema_version: u32,
    pub rate_limit: ProfileRateLimit,
    pub plugin_health: ProfileHealth,
    #[serde(default)]
    pub feature_flags: BTreeMap<String, bool>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct ProfileRateLimit {
    pub token_bucket_capacity: u32,
    pub token_bucket_refill_per_second: u32,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct ProfileHealth {
    pub window_seconds: u64,
    pub error_rate_percent: u8,
    pub p95_baseline_multiplier: u8,
    pub cooldown_seconds: u64,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct ProfileReceipt {
    pub state: String,
    pub revision: u64,
    pub snapshot_id: String,
}

pub struct ProfileConfirmation {
    address: SocketAddr,
    command: ProfileCommand,
    token: Zeroizing<String>,
    expires_in_seconds: u64,
    fields: Vec<String>,
}

impl ProfileConfirmation {
    pub fn expires_in_seconds(&self) -> u64 {
        self.expires_in_seconds
    }

    pub fn fields(&self) -> &[String] {
        &self.fields
    }
}

impl fmt::Debug for ProfileConfirmation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ProfileConfirmation")
            .field("revision", &self.command.expected_revision)
            .field("expires_in_seconds", &self.expires_in_seconds)
            .finish_non_exhaustive()
    }
}

#[derive(Deserialize)]
struct Preview {
    state: String,
    revision: u64,
    confirmation_token: String,
    expires_in_seconds: u64,
    fields: Vec<String>,
}

impl ProfileOperator {
    pub fn from_system_credentials(address: SocketAddr) -> Result<Self, ClientError> {
        let token = agent_local_credentials::profile_token(address)
            .map_err(|_| ClientError::Protocol("profile credential storage is unavailable"))?
            .ok_or(ClientError::Protocol(
                "a current managed profile credential is required",
            ))?;
        Self::from_token(address, token.as_str())
    }

    pub fn from_token(address: SocketAddr, token: &str) -> Result<Self, ClientError> {
        LoopbackTransport::new(address, Some(token)).map(Self)
    }

    pub async fn status(&self) -> Result<ProfileStatus, ClientError> {
        let status: ProfileStatus = self
            .0
            .json_with_status(
                Method::GET,
                BASE,
                None,
                REQUEST_TIMEOUT,
                Some(StatusCode::OK),
            )
            .await?;
        let valid_previous = match &status.previous_snapshot_id {
            Some(id) => status.revision > 1 && snapshot_matches(id, status.revision - 1),
            None => status.revision == 1,
        };
        if status.revision == 0
            || !snapshot_matches(&status.snapshot_id, status.revision)
            || !valid_previous
            || status.schema_version == 0
            || status.rate_limit.token_bucket_capacity == 0
            || status.rate_limit.token_bucket_refill_per_second == 0
            || status.plugin_health.window_seconds == 0
            || status.plugin_health.cooldown_seconds == 0
            || !(1..=100).contains(&status.plugin_health.error_rate_percent)
            || status.plugin_health.p95_baseline_multiplier == 0
        {
            return Err(ClientError::Protocol("invalid profile status binding"));
        }
        Ok(status)
    }

    pub async fn prepare(
        &self,
        command: &ProfileCommand,
    ) -> Result<ProfileConfirmation, ClientError> {
        command.validate()?;
        let preview: Preview = self.post(command, None).await?;
        let token = Zeroizing::new(preview.confirmation_token);
        if preview.state != "confirmation_required"
            || preview.revision != command.expected_revision
            || !is_lower_hex_digest(&token)
            || !(1..=60).contains(&preview.expires_in_seconds)
            || !(1..=512).contains(&preview.fields.len())
            || preview.fields.iter().any(|path| !valid_field(path))
        {
            return Err(ClientError::Protocol(
                "invalid profile confirmation binding",
            ));
        }
        Ok(ProfileConfirmation {
            address: self.0.address(),
            command: command.clone(),
            token,
            expires_in_seconds: preview.expires_in_seconds,
            fields: preview.fields,
        })
    }

    pub async fn confirm(
        &self,
        confirmation: &ProfileConfirmation,
    ) -> Result<ProfileReceipt, ClientError> {
        if confirmation.address != self.0.address() {
            return Err(ClientError::Protocol(
                "profile confirmation belongs to another service",
            ));
        }
        let command = &confirmation.command;
        let result: ProfileReceipt = self.post(command, Some(&confirmation.token)).await?;
        if result.state != "applied"
            || Some(result.revision) != command.expected_revision.checked_add(1)
            || !snapshot_matches(&result.snapshot_id, result.revision)
        {
            return Err(ClientError::Protocol("invalid profile publication receipt"));
        }
        Ok(result)
    }

    async fn post<T: serde::de::DeserializeOwned>(
        &self,
        command: &ProfileCommand,
        token: Option<&str>,
    ) -> Result<T, ClientError> {
        let mut body = json!({"request_id":command.request_id,"idempotency_key":command.idempotency_key,
            "expected_revision":command.expected_revision});
        let action = match &command.change {
            ProfileChange::Update(yaml) => {
                body["yaml"] = Value::String(yaml.clone());
                "update"
            }
            ProfileChange::Rollback => "rollback",
        };
        if let Some(token) = token {
            body["confirmation_token"] = json!(token);
        }
        self.0
            .json_with_status(
                Method::POST,
                &format!("{BASE}/{action}"),
                Some(body),
                REQUEST_TIMEOUT,
                Some(StatusCode::ACCEPTED),
            )
            .await
    }
}

impl ProfileCommand {
    fn validate(&self) -> Result<(), ClientError> {
        let valid_key = |value: &str| {
            (1..=128).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_graphic())
        };
        if self.expected_revision == 0
            || self.expected_revision == u64::MAX
            || !valid_key(&self.request_id)
            || !valid_key(&self.idempotency_key)
            || matches!(&self.change, ProfileChange::Update(yaml) if yaml.trim().is_empty() || yaml.len() > MAX_YAML)
        {
            return Err(ClientError::Protocol("invalid profile operation"));
        }
        Ok(())
    }
}

fn snapshot_matches(id: &str, revision: u64) -> bool {
    id.strip_prefix(&format!("profile:{revision}:"))
        .is_some_and(is_lower_hex_digest)
}

fn valid_field(path: &str) -> bool {
    (1..=256).contains(&path.len())
        && path
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}
