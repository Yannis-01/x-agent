//! 将客户端的短期设备令牌保存在当前用户的系统凭据库。

use std::{
    env, fmt, io,
    net::SocketAddr,
    time::{SystemTime, UNIX_EPOCH},
};
use zeroize::Zeroizing;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
mod managed;
mod model;
mod operator;
mod settings_model;
#[cfg(windows)]
mod windows;
pub use env_access::{launcher_bearer, launcher_checkpoint_key};
pub use managed::{load_service_key, save_service_key};
pub use model::{
    MAX_MODEL_CREDENTIAL_BYTES, load_model_credential, remove_model_credential,
    save_model_credential,
};
pub use operator::{
    approval_device_reference, approval_token, browser_bootstrap_device_reference,
    browser_bootstrap_token, maintenance_token, plugin_device_reference, plugin_emergency_token,
    plugin_token, profile_device_reference, profile_token, save_approval_token,
    save_browser_bootstrap_token, save_maintenance_token, save_plugin_emergency_token,
    save_plugin_token, save_profile_token,
};

pub use settings_model::{protect_settings_model_credential, unprotect_settings_model_credential};

const TOKEN_BYTES: usize = 64;
const EXPIRY_BYTES: usize = size_of::<u64>();
const MAX_DEVICE_TTL_SECONDS: u64 = 15 * 60;
const BLOB_BYTES: usize = EXPIRY_BYTES + TOKEN_BYTES;
type StoredBlob = Zeroizing<[u8; BLOB_BYTES]>;
type SecretBlob = Zeroizing<Vec<u8>>;

#[derive(Debug, thiserror::Error)]
pub enum CredentialError {
    #[error("CodeAgent credentials require a nonzero loopback socket address")]
    InvalidEndpoint,
    #[error("invalid CodeAgent credential")]
    InvalidCredential,
    #[error("system clock is unavailable")]
    ClockUnavailable,
    #[error("system credential storage is unavailable on this platform")]
    UnsupportedPlatform,
    #[error("system credential operation failed")]
    Platform(#[source] io::Error),
}

pub struct SecretToken(Zeroizing<String>);

impl SecretToken {
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

impl fmt::Debug for SecretToken {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("SecretToken([REDACTED])")
    }
}

/// 优先读取启动器显式传入的值，其次读取当前系统会话对应端点的短期令牌。
pub fn client_token(address: SocketAddr) -> Result<Option<SecretToken>, CredentialError> {
    let target = endpoint(address)?;
    resolve_token(env_access::bearer(), || {
        read_at(&SystemBackend, &target, unix_now()?)
    })
}

/// 由受信任启动器在确认设备并取得短期令牌后调用。
/// `expires_at` 使用服务端返回的 Unix 秒。
pub fn save_device_token(
    address: SocketAddr,
    token: &str,
    expires_at: i64,
) -> Result<(), CredentialError> {
    let target = endpoint(address)?;
    let expires_at = u64::try_from(expires_at).map_err(|_| CredentialError::InvalidCredential)?;
    write_at(&SystemBackend, &target, token, expires_at, unix_now()?)
}

/// 启动器在注销或撤销本机设备后清理对应端点的缓存。
pub fn clear_device_token(address: SocketAddr) -> Result<(), CredentialError> {
    SystemBackend.delete(&endpoint(address)?)
}

/// 返回供受信任设备注册使用的公开凭据引用。
pub fn windows_device_reference(address: SocketAddr) -> Result<String, CredentialError> {
    Ok(format!("wincred://{}", endpoint(address)?))
}

pub fn system_device_reference(address: SocketAddr) -> Result<String, CredentialError> {
    Ok(system_reference(&endpoint(address)?))
}

fn system_reference(target: &str) -> String {
    let scheme = if cfg!(windows) {
        "wincred"
    } else if cfg!(target_os = "macos") {
        "keychain"
    } else {
        "secret-service"
    };
    format!("{scheme}://{target}")
}

fn resolve_token(
    from_launcher: Result<String, env::VarError>,
    from_store: impl FnOnce() -> Result<Option<SecretToken>, CredentialError>,
) -> Result<Option<SecretToken>, CredentialError> {
    match from_launcher {
        Ok(value) => {
            let token = Zeroizing::new(value);
            if token.is_empty() || !token.bytes().all(|byte| byte.is_ascii_graphic()) {
                return Err(CredentialError::InvalidCredential);
            }
            Ok(Some(SecretToken(token)))
        }
        Err(env::VarError::NotPresent) => from_store(),
        Err(env::VarError::NotUnicode(_)) => Err(CredentialError::InvalidCredential),
    }
}

fn endpoint(address: SocketAddr) -> Result<String, CredentialError> {
    if !address.ip().is_loopback() || address.port() == 0 {
        return Err(CredentialError::InvalidEndpoint);
    }
    Ok(format!("CodeAgent/Client/DeviceToken/v1/{address}"))
}

fn unix_now() -> Result<u64, CredentialError> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .map_err(|_| CredentialError::ClockUnavailable)
}

fn read_at(
    backend: &impl Backend,
    target: &str,
    now: u64,
) -> Result<Option<SecretToken>, CredentialError> {
    let Some(blob) = backend.read(target)? else {
        return Ok(None);
    };
    let (expiry, bytes) = blob.split_at(EXPIRY_BYTES);
    let expires_at = u64::from_le_bytes(expiry.try_into().expect("固定的到期字段长度"));
    if expires_at <= now {
        return Ok(None);
    }
    if expires_at - now > MAX_DEVICE_TTL_SECONDS {
        return Err(CredentialError::InvalidCredential);
    }
    let value = std::str::from_utf8(bytes).map_err(|_| CredentialError::InvalidCredential)?;
    validate_device_token(value)?;
    Ok(Some(SecretToken(Zeroizing::new(value.to_owned()))))
}

fn write_at(
    backend: &impl Backend,
    target: &str,
    token: &str,
    expires_at: u64,
    now: u64,
) -> Result<(), CredentialError> {
    validate_device_token(token)?;
    if expires_at <= now || expires_at - now > MAX_DEVICE_TTL_SECONDS {
        return Err(CredentialError::InvalidCredential);
    }
    // 同一条系统凭据原子保存到期时间和令牌，防止部分更新。
    let mut blob = StoredBlob::new([0; BLOB_BYTES]);
    blob[..EXPIRY_BYTES].copy_from_slice(&expires_at.to_le_bytes());
    blob[EXPIRY_BYTES..].copy_from_slice(token.as_bytes());
    backend.write(target, &mut blob)
}

fn validate_device_token(token: &str) -> Result<(), CredentialError> {
    if token.len() == TOKEN_BYTES
        && token
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        Ok(())
    } else {
        Err(CredentialError::InvalidCredential)
    }
}

struct SystemBackend;

trait Backend {
    fn read(&self, target: &str) -> Result<Option<StoredBlob>, CredentialError>;
    fn write(&self, target: &str, blob: &mut StoredBlob) -> Result<(), CredentialError>;
    fn delete(&self, target: &str) -> Result<(), CredentialError>;
}

impl Backend for SystemBackend {
    fn read(&self, target: &str) -> Result<Option<StoredBlob>, CredentialError> {
        self.read_secret(target)?
            .map(|value| {
                let bytes = value
                    .as_slice()
                    .try_into()
                    .map_err(|_| CredentialError::InvalidCredential)?;
                Ok(StoredBlob::new(bytes))
            })
            .transpose()
    }

    fn write(&self, target: &str, blob: &mut StoredBlob) -> Result<(), CredentialError> {
        self.write_secret(target, &mut blob[..])
    }

    fn delete(&self, target: &str) -> Result<(), CredentialError> {
        self.delete_secret(target)
    }
}

trait VaultBackend {
    fn read_secret(&self, target: &str) -> Result<Option<SecretBlob>, CredentialError>;
    fn write_secret(&self, target: &str, value: &mut [u8]) -> Result<(), CredentialError>;
    fn delete_secret(&self, target: &str) -> Result<(), CredentialError>;
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
impl VaultBackend for SystemBackend {
    fn read_secret(&self, _target: &str) -> Result<Option<SecretBlob>, CredentialError> {
        Ok(None)
    }

    fn write_secret(&self, _target: &str, _blob: &mut [u8]) -> Result<(), CredentialError> {
        Err(CredentialError::UnsupportedPlatform)
    }

    fn delete_secret(&self, _target: &str) -> Result<(), CredentialError> {
        Err(CredentialError::UnsupportedPlatform)
    }
}

#[cfg(test)]
#[path = "../tests/unit/tests.rs"]
mod tests;

mod env_access;
