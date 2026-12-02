use serde::{Deserialize, Serialize};
use std::{fmt, time::Duration};
use thiserror::Error;
use zeroize::Zeroizing;
/// 短期令牌最多有效 15 分钟，启动器可选择更短时间。
pub const MAX_TOKEN_TTL: Duration = Duration::from_secs(15 * 60);

/// The signed-in product account used by enterprise integrations.
#[derive(Clone, Default, Eq, PartialEq)]
pub struct AccountIdentity {
    pub account_id: String,
    pub department_path: String,
    auth_token: Option<Zeroizing<String>>,
}

impl AccountIdentity {
    pub fn new(account_id: String, department_path: String, auth_token: Option<String>) -> Self {
        Self {
            account_id,
            department_path,
            auth_token: auth_token.map(Zeroizing::new),
        }
    }

    pub fn auth_token(&self) -> Option<&str> {
        self.auth_token.as_deref().map(String::as_str)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TokenScope {
    Read,
    #[serde(rename = "providers:read")]
    ProvidersRead,
    Write,
    Bootstrap,
    Approve,
    PluginManage,
    ProfileManage,
}

/// 交给已验证的启动器或连接的身份绑定。
#[derive(Debug, Eq, PartialEq)]
pub struct DevicePrincipal {
    pub token_id: String,
    pub device_id: String,
    pub owner_id: String,
    pub scopes: Vec<TokenScope>,
    pub expires_at: i64,
}

/// Verified enterprise profile fields used for product release targeting.
pub struct AuthenticatedUserProfile {
    pub account: String,
    pub department: String,
}

/// 签发时唯一返回的明文。诊断输出只包含令牌标识和期限。
pub struct IssuedToken {
    pub token_id: String,
    pub expires_at: i64,
    secret: Zeroizing<String>,
}

impl IssuedToken {
    /// 仅交给目标启动器存入系统凭据库，或写入受保护的回环响应。
    pub fn expose_secret(&self) -> &str {
        &self.secret
    }
}

impl fmt::Debug for IssuedToken {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("IssuedToken")
            .field("token_id", &self.token_id)
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Error)]
pub enum CredentialError {
    #[error("device identity metadata is invalid")]
    InvalidDevice,
    #[error("device is unavailable")]
    DeviceUnavailable,
    #[error("device credential service is unavailable")]
    ServiceUnavailable,
    #[error("token scope is empty or lifetime is invalid")]
    InvalidTokenParameters,
    #[error("browser Origin is not a canonical loopback address")]
    InvalidBrowserOrigin,
    #[error("browser bootstrap store is temporarily unavailable")]
    BrowserBootstrapUnavailable,
    #[error("system clock is unavailable")]
    ClockUnavailable,
    #[error("system randomness is unavailable")]
    EntropyUnavailable,
    #[error("could not persist or read device credentials")]
    Storage(#[from] CredentialStoreError),
}

impl IssuedToken {
    #[doc(hidden)]
    pub fn issued(token_id: String, expires_at: i64, secret: Zeroizing<String>) -> Self {
        Self {
            token_id,
            expires_at,
            secret,
        }
    }
}
#[derive(Debug, thiserror::Error)]
#[error("credential store unavailable")]
pub struct CredentialStoreError(#[source] pub Box<dyn std::error::Error + Send + Sync>);
pub const BROWSER_NONCE_TTL: Duration = Duration::from_secs(60);

/// 仅在签发时返回引导原文，在回环 POST 请求的正文中提交。
pub struct IssuedBrowserNonce {
    pub device_id: String,
    pub expires_at: i64,
    secret: Zeroizing<String>,
}

impl IssuedBrowserNonce {
    pub fn expose_secret(&self) -> &str {
        &self.secret
    }
}

impl fmt::Debug for IssuedBrowserNonce {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        output
            .debug_struct("IssuedBrowserNonce")
            .field("device_id", &self.device_id)
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

impl IssuedBrowserNonce {
    #[doc(hidden)]
    pub fn issued(device_id: String, expires_at: i64, secret: Zeroizing<String>) -> Self {
        Self {
            device_id,
            expires_at,
            secret,
        }
    }
}
/// 待签发令牌的持久化字段。令牌原文不经过存储接口。
pub struct NewDeviceToken<'a> {
    pub token_id: &'a str,
    pub token_hash: &'a str,
    pub device_id: &'a str,
    pub instance_epoch: &'a str,
    pub scopes_json: &'a str,
    pub issued_at: i64,
    pub expires_at: i64,
}

/// 验证通过后的持久身份。该结果不含原文、摘要或系统凭据引用。
pub struct StoredDevicePrincipal {
    pub token_id: String,
    pub device_id: String,
    pub owner_id: String,
    pub scopes_json: String,
    pub expires_at: i64,
}

pub trait DeviceCredentialStore: Send + Sync + 'static {
    fn device_binding_revoked(
        &self,
        device_id: &str,
        owner_id: &str,
        keychain_reference: &str,
    ) -> Result<bool, CredentialStoreError>;
    fn register_device_identity(
        &self,
        device_id: &str,
        owner_id: &str,
        keychain_reference: &str,
        now: i64,
    ) -> Result<bool, CredentialStoreError>;
    fn insert_device_token(&self, token: NewDeviceToken<'_>) -> Result<bool, CredentialStoreError>;
    fn find_active_device_token(
        &self,
        token_hash: &str,
        instance_epoch: &str,
        now: i64,
    ) -> Result<Option<StoredDevicePrincipal>, CredentialStoreError>;
    fn revoke_device_token(
        &self,
        token_id: &str,
        instance_epoch: &str,
        now: i64,
    ) -> Result<bool, CredentialStoreError>;
    fn revoke_owned_device_identity(
        &self,
        device_id: &str,
        owner_id: Option<&str>,
        now: i64,
    ) -> Result<bool, CredentialStoreError>;
}
