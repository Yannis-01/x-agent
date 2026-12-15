//! 受信任本机启动器使用的设备凭据服务。

pub use agent_local_credentials::{
    protect_settings_model_credential, unprotect_settings_model_credential,
};
use cordis_plugin_sdk::GenerationCancellation;
pub use identity_and_credentials_contracts::identity::{
    BROWSER_NONCE_TTL, CredentialError, DevicePrincipal, IssuedBrowserNonce, IssuedToken,
    MAX_TOKEN_TTL, TokenScope,
};
use identity_and_credentials_contracts::identity::{DeviceCredentialStore, NewDeviceToken};
pub use identity_and_credentials_contracts::services::{
    DeviceCredentials, DeviceCredentialsBackend,
};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::sync::watch;
use zeroize::Zeroizing;

mod browser;
mod launcher_renewal;
pub use launcher_renewal::{LAUNCHER_RENEWAL_INTERVAL, refresh_launcher_credential};
mod platform_login;
mod plugin;
mod revocation;
pub mod revocation_http;

pub use plugin::{DeviceCredentialsPlugin, PublishAuthenticatedUserProfilePlugin, login_cli};
pub use plugin::{
    LoginProviderLease, LoginProviderPlugin, LoginProviderPluginConfig, LoginProviderService,
    PlatformLoginCommandBinding, PlatformLoginCommandClient, PlatformLoginControl,
    PlatformLoginExtension, PlatformLoginPlugin, PlatformLoginPluginConfig,
};

pub use revocation::{LocalDeviceRevocationError, revoke_local_device};

const SECRET_BYTES: usize = 32;

/// 一个服务实例创建一次。克隆共享同一 epoch，重新启动创建新的 epoch。
#[derive(Clone)]
pub struct CredentialManager {
    store: Arc<dyn DeviceCredentialStore>,
    instance_epoch: String,
    browser: browser::BrowserBootstrap,
    revocations: watch::Sender<()>,
    generation: Option<GenerationCancellation>,
    // 先释放 SQLite 连接，再释放最后一份实例锁，避免离线命令遇到仍可写的凭据。
    _instance_lock: Option<Arc<File>>,
}

impl CredentialManager {
    pub fn new(store: impl DeviceCredentialStore) -> Result<Self, CredentialError> {
        Ok(Self {
            store: Arc::new(store),
            instance_epoch: random_hex::<16>()?,
            browser: browser::BrowserBootstrap::new()?,
            revocations: watch::channel(()).0,
            generation: None,
            _instance_lock: None,
        })
    }

    fn is_active(&self) -> bool {
        self.generation
            .as_ref()
            .is_none_or(|generation| !generation.is_cancelled())
    }

    fn require_active(&self) -> Result<(), CredentialError> {
        self.is_active()
            .then_some(())
            .ok_or(CredentialError::ServiceUnavailable)
    }

    /// 调用方应先验证本机启动器的身份，再使用可信主体和系统凭据引用注册设备。
    pub fn register_device(
        &self,
        device_id: &str,
        owner_id: &str,
        keychain_reference: &str,
    ) -> Result<(), CredentialError> {
        self.require_active()?;
        if ![device_id, owner_id, keychain_reference]
            .iter()
            .all(|value| valid_metadata(value))
        {
            return Err(CredentialError::InvalidDevice);
        }
        if self.store.register_device_identity(
            device_id,
            owner_id,
            keychain_reference,
            unix_now()?,
        )? {
            return Ok(());
        }
        Err(CredentialError::DeviceUnavailable)
    }

    /// 签发前调用方应已验证注册凭据，设备标识不能作为注册凭据使用。
    pub fn issue_token(
        &self,
        device_id: &str,
        scopes: &[TokenScope],
        ttl: Duration,
    ) -> Result<IssuedToken, CredentialError> {
        self.issue_at(device_id, scopes, ttl, unix_now()?)
    }

    /// 可信启动器只识别与本机凭据引用完全匹配的历史撤销。
    pub fn device_binding_revoked(
        &self,
        device_id: &str,
        owner_id: &str,
        keychain_reference: &str,
    ) -> Result<bool, CredentialError> {
        self.require_active()?;
        let revoked = self
            .store
            .device_binding_revoked(device_id, owner_id, keychain_reference)?;
        self.require_active()?;
        Ok(revoked)
    }

    pub fn authenticate(
        &self,
        presented_secret: &str,
        required_scope: TokenScope,
    ) -> Result<Option<DevicePrincipal>, CredentialError> {
        self.authenticate_at(presented_secret, required_scope, unix_now()?)
    }

    /// 仅供已验证的浏览器票据复验其原设备凭据，摘要本身不是传输令牌。
    pub(crate) fn browser_read_principal(
        &self,
        digest: &str,
    ) -> Result<Option<DevicePrincipal>, CredentialError> {
        Ok(self.principal_at(digest, unix_now()?)?.filter(|principal| {
            principal.owner_id == "local-user"
                && principal.scopes.contains(&TokenScope::Read)
                && !principal.scopes.contains(&TokenScope::Bootstrap)
        }))
    }

    pub fn revoke_token(&self, token_id: &str) -> Result<bool, CredentialError> {
        self.require_active()?;
        let revoked =
            self.store
                .revoke_device_token(token_id, &self.instance_epoch, unix_now()?)?;
        if revoked {
            self.revocations.send_replace(());
        }
        Ok(revoked)
    }

    pub fn revoke_device(&self, device_id: &str) -> Result<bool, CredentialError> {
        self.revoke_device_for_owner(device_id, None)
    }

    pub(crate) fn revoke_local_device(&self, device_id: &str) -> Result<bool, CredentialError> {
        self.revoke_device_for_owner(device_id, Some("local-user"))
    }

    fn revoke_device_for_owner(
        &self,
        device_id: &str,
        owner: Option<&str>,
    ) -> Result<bool, CredentialError> {
        self.require_active()?;
        if !valid_metadata(device_id) {
            return Err(CredentialError::InvalidDevice);
        }
        let revoked = self
            .store
            .revoke_owned_device_identity(device_id, owner, unix_now()?)?;
        if revoked {
            self.revocations.send_replace(());
        }
        Ok(revoked)
    }

    pub(crate) fn revoke_presented(&self, secret: &str) -> Result<bool, CredentialError> {
        self.require_active()?;
        if !valid_secret(secret) {
            return Ok(false);
        }
        let Some(principal) = self.principal_at(&token_digest(secret), unix_now()?)? else {
            return Ok(false);
        };
        if principal.owner_id != "local-user"
            || principal.scopes.contains(&TokenScope::Bootstrap)
            || !principal
                .scopes
                .iter()
                .any(|scope| matches!(scope, TokenScope::Read | TokenScope::Write))
        {
            return Ok(false);
        }
        self.revoke_token(&principal.token_id)?;
        Ok(true)
    }

    /// 撤销只在提交后唤醒订阅。鉴权结论仍以 SQLite 为准。
    pub(crate) fn revocations(&self) -> watch::Receiver<()> {
        self.revocations.subscribe()
    }

    fn issue_at(
        &self,
        device_id: &str,
        scopes: &[TokenScope],
        ttl: Duration,
        now: i64,
    ) -> Result<IssuedToken, CredentialError> {
        self.require_active()?;
        if !valid_metadata(device_id) {
            return Err(CredentialError::InvalidDevice);
        }
        if scopes.is_empty()
            || !valid_token_ttl(ttl)
            || [
                TokenScope::Approve,
                TokenScope::PluginManage,
                TokenScope::ProfileManage,
            ]
            .into_iter()
            .any(|operator| {
                scopes.contains(&operator) && scopes.iter().any(|scope| *scope != operator)
            })
        {
            return Err(CredentialError::InvalidTokenParameters);
        }
        let expires_at = now
            .checked_add(ttl.as_secs() as i64)
            .ok_or(CredentialError::ClockUnavailable)?;
        let mut scopes = scopes.to_vec();
        scopes.sort_unstable();
        scopes.dedup();
        let scopes_json =
            serde_json::to_string(&scopes).map_err(|_| CredentialError::InvalidTokenParameters)?;
        let token = IssuedToken::issued(
            random_hex::<16>()?,
            expires_at,
            Zeroizing::new(random_hex::<SECRET_BYTES>()?),
        );
        let accepted = self.store.insert_device_token(NewDeviceToken {
            token_id: &token.token_id,
            token_hash: &token_digest(token.expose_secret()),
            device_id,
            instance_epoch: &self.instance_epoch,
            scopes_json: &scopes_json,
            issued_at: now,
            expires_at,
        })?;
        if accepted {
            Ok(token)
        } else {
            Err(CredentialError::DeviceUnavailable)
        }
    }

    fn authenticate_at(
        &self,
        secret: &str,
        required_scope: TokenScope,
        now: i64,
    ) -> Result<Option<DevicePrincipal>, CredentialError> {
        self.require_active()?;
        if !valid_secret(secret) {
            return Ok(None);
        }
        Ok(self
            .principal_at(&token_digest(secret), now)?
            .filter(|principal| principal.scopes.contains(&required_scope)))
    }

    fn principal_at(
        &self,
        digest: &str,
        now: i64,
    ) -> Result<Option<DevicePrincipal>, CredentialError> {
        self.require_active()?;
        let principal = self
            .store
            .find_active_device_token(digest, &self.instance_epoch, now)?;
        // 读取期间发生退役时，旧凭据不能创建新的授权结论。
        self.require_active()?;
        Ok(principal.and_then(|principal| {
            // 拒绝旧库中损坏或包含无法识别权限的记录。
            let scopes: Vec<TokenScope> = serde_json::from_str(&principal.scopes_json).ok()?;
            Some(DevicePrincipal {
                token_id: principal.token_id,
                device_id: principal.device_id,
                owner_id: principal.owner_id,
                scopes,
                expires_at: principal.expires_at,
            })
        }))
    }
}

fn valid_metadata(value: &str) -> bool {
    !value.is_empty()
        && value.trim() == value
        && value.len() <= 512
        && !value.chars().any(char::is_control)
}

pub fn token_digest(secret: &str) -> String {
    hex::encode(Sha256::digest(secret.as_bytes()))
}

fn valid_secret(secret: &str) -> bool {
    secret.len() == SECRET_BYTES * 2
        && secret
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn valid_token_ttl(ttl: Duration) -> bool {
    ttl.subsec_nanos() == 0 && !ttl.is_zero() && ttl <= MAX_TOKEN_TTL
}

fn random_hex<const SIZE: usize>() -> Result<String, CredentialError> {
    Ok(hex::encode(random_bytes::<SIZE>()?))
}

fn random_bytes<const SIZE: usize>() -> Result<[u8; SIZE], CredentialError> {
    let mut raw = [0_u8; SIZE];
    getrandom::fill(&mut raw).map_err(|_| CredentialError::EntropyUnavailable)?;
    Ok(raw)
}

fn unix_now() -> Result<i64, CredentialError> {
    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| CredentialError::ClockUnavailable)?;
    i64::try_from(elapsed.as_secs()).map_err(|_| CredentialError::ClockUnavailable)
}

#[cfg(test)]
#[path = "../tests/unit/credentials/tests.rs"]
mod tests;

impl DeviceCredentialsBackend for CredentialManager {
    fn register_device(
        &self,
        device_id: &str,
        owner_id: &str,
        keychain_reference: &str,
    ) -> Result<(), CredentialError> {
        self.register_device(device_id, owner_id, keychain_reference)
    }
    fn issue_token(
        &self,
        device_id: &str,
        scopes: &[TokenScope],
        ttl: Duration,
    ) -> Result<IssuedToken, CredentialError> {
        self.issue_token(device_id, scopes, ttl)
    }
    fn device_binding_revoked(
        &self,
        device_id: &str,
        owner_id: &str,
        keychain_reference: &str,
    ) -> Result<bool, CredentialError> {
        self.device_binding_revoked(device_id, owner_id, keychain_reference)
    }
    fn authenticate(
        &self,
        presented_secret: &str,
        required_scope: TokenScope,
    ) -> Result<Option<DevicePrincipal>, CredentialError> {
        self.authenticate(presented_secret, required_scope)
    }
    fn browser_read_principal(
        &self,
        digest: &str,
    ) -> Result<Option<DevicePrincipal>, CredentialError> {
        self.browser_read_principal(digest)
    }
    fn revoke_token(&self, token_id: &str) -> Result<bool, CredentialError> {
        self.revoke_token(token_id)
    }
    fn revoke_device(&self, device_id: &str) -> Result<bool, CredentialError> {
        self.revoke_device(device_id)
    }
    fn revoke_local_device(&self, device_id: &str) -> Result<bool, CredentialError> {
        self.revoke_local_device(device_id)
    }
    fn revoke_presented(&self, secret: &str) -> Result<bool, CredentialError> {
        self.revoke_presented(secret)
    }
    fn revocations(&self) -> watch::Receiver<()> {
        self.revocations()
    }
    fn issue_browser_nonce(
        &self,
        launcher_token: &str,
        origin: &str,
        scopes: &[TokenScope],
        token_ttl: Duration,
    ) -> Result<Option<IssuedBrowserNonce>, CredentialError> {
        self.issue_browser_nonce(launcher_token, origin, scopes, token_ttl)
    }
    fn redeem_browser_nonce(
        &self,
        nonce: &str,
        device_id: &str,
        origin: &str,
    ) -> Result<Option<IssuedToken>, CredentialError> {
        self.redeem_browser_nonce(nonce, device_id, origin)
    }
    fn browser_csrf_proof(&self, secret: &str) -> String {
        self.browser_csrf_proof(secret)
    }
    fn verify_browser_csrf(&self, secret: &str, proof: &str) -> bool {
        self.verify_browser_csrf(secret, proof)
    }
}

pub fn create_credentials(
    store: impl DeviceCredentialStore,
) -> Result<DeviceCredentials, CredentialError> {
    Ok(DeviceCredentials::from_backend(CredentialManager::new(
        store,
    )?))
}

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory};
